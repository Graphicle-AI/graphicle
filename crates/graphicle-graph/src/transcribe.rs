// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/transcribe.py
//! Port of graphify/transcribe.py. Native orchestration, Whisper and media IO.
use crate::{Result, build::Diagnostics, dedup_strings::whitespace, fsutil, paths, security};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};
use unicode_normalization::UnicodeNormalization;

pub use crate::transcribe_native::{NativeDownloader, NativeSpeech};
pub const VIDEO_EXTENSIONS: &[&str] = &[
    ".mp4", ".mov", ".webm", ".mkv", ".avi", ".m4v", ".mp3", ".wav", ".m4a", ".ogg",
];
pub const URL_PREFIXES: &[&str] = &["http://", "https://", "www."];
pub const DEFAULT_MODEL: &str = "base";
pub const FALLBACK_PROMPT: &str = "Use proper punctuation and paragraph breaks.";
pub type Environment = BTreeMap<String, String>;

pub fn model_name(env: &Environment) -> &str {
    env.get("GRAPHICLE_WHISPER_MODEL")
        .map(String::as_str)
        .unwrap_or(DEFAULT_MODEL)
}
pub fn is_url(path: &str) -> bool {
    URL_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
}
pub fn build_whisper_prompt(nodes: &[Value], env: &Environment) -> Result<String> {
    if nodes.is_empty() {
        return Ok(FALLBACK_PROMPT.into());
    }
    if let Some(override_) = env
        .get("GRAPHICLE_WHISPER_PROMPT")
        .filter(|s| !s.is_empty())
    {
        return Ok(override_.clone());
    }
    let labels: Vec<_> = nodes
        .iter()
        .take(10)
        .filter_map(|n| crate::build::truthy(&n["label"]).then_some(&n["label"]))
        .take(5)
        .map(|v| v.as_str().ok_or("TypeError: topic labels must be strings"))
        .collect::<std::result::Result<_, _>>()?;
    if labels.is_empty() {
        return Ok(FALLBACK_PROMPT.into());
    }
    Ok(format!(
        "Technical discussion about {}. {FALLBACK_PROMPT}",
        labels.join(", ")
    ))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Transcript {
    pub segments: Vec<String>,
    pub language: String,
}
pub trait SpeechEngine: Send + Sync {
    fn transcribe(&self, path: &Path, model: &str, initial_prompt: &str) -> Result<Transcript>;
}
pub trait Downloader: Send + Sync {
    fn download(&self, url: &str, output_dir: &Path, d: &mut Diagnostics) -> Result<PathBuf>;
}
pub struct Runtime {
    pub env: Environment,
    pub speech: Arc<dyn SpeechEngine>,
    pub downloader: Arc<dyn Downloader>,
}
impl Default for Runtime {
    fn default() -> Self {
        Self::from_env(std::env::vars().collect())
    }
}
fn ensure_safe_output_dir(out: &Path, is_default: bool) -> Result<()> {
    if fsutil::chosen_folder_leads_away(out) {
        return Err("OSError: refusing to use remote transcript output directory".into());
    }
    if is_default {
        crate::fsutil::own_output_folder(Path::new(paths::OUT_DIR.as_str()), out)
            .map_err(|e| format!("OSError: {e}"))?;
    } else if !out.is_absolute() {
        if out
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty())
            .any(fsutil::is_link)
        {
            return Err("OSError: refusing to use symlinked transcript output directory".into());
        }
    } else if fsutil::is_link(out) {
        return Err("OSError: refusing to use symlinked transcript output directory".into());
    }
    std::fs::create_dir_all(out).map_err(|e| format!("OSError: {e}"))?;
    if fsutil::is_link(out) || fsutil::chosen_folder_leads_away(out) {
        return Err(
            "OSError: refusing to use symlinked or remote transcript output directory".into(),
        );
    }
    Ok(())
}

/// Where the transcript of `audio` goes: `{stem}.txt`, or, when that is the
/// transcript of another recording of the same name, `{stem}_{hash}.txt`.
/// With it, the file that records whose transcript `{stem}.txt` is, and this
/// recording's own mark. A transcript without such a record (an older
/// version wrote none) is taken for this recording's.
struct TranscriptPlace {
    path: PathBuf,
    record: Option<PathBuf>,
    mark: String,
}
fn transcript_place(out: &Path, input: &str, audio: &Path) -> TranscriptPlace {
    let stem = audio.file_stem().unwrap_or_default().to_string_lossy();
    let key = if is_url(input) {
        input.to_owned()
    } else {
        let resolved = fsutil::resolve_missing(audio).unwrap_or_else(|_| audio.to_path_buf());
        fsutil::path_string(&resolved)
    };
    let digest = format!(
        "{:x}",
        Sha256::digest(key.nfc().collect::<String>().as_bytes())
    );
    let plain = out.join(format!("{stem}.txt"));
    let record = out.join(format!(".{stem}.txt.source"));
    let of_another = std::fs::symlink_metadata(&plain).is_ok()
        && crate::stored_paths::read_own(&record, 64)
            .is_ok_and(|recorded| recorded != digest.as_bytes());
    TranscriptPlace {
        path: if of_another {
            out.join(format!("{stem}_{}.txt", &digest[..8]))
        } else {
            plain
        },
        record: (!of_another).then_some(record),
        mark: digest,
    }
}

impl Runtime {
    pub fn from_env(env: Environment) -> Self {
        Self {
            speech: Arc::new(NativeSpeech { env: env.clone() }),
            downloader: Arc::new(NativeDownloader { env: env.clone() }),
            env,
        }
    }
    pub fn transcribe(
        &self,
        input: &str,
        output_dir: Option<&Path>,
        initial_prompt: Option<&str>,
        force: bool,
        d: &mut Diagnostics,
    ) -> Result<PathBuf> {
        let default_dir = paths::out_path(&["transcripts".into()]);
        let custom = output_dir.filter(|p| !p.as_os_str().is_empty());
        let (out, is_default) = match custom {
            Some(p) => (p, false),
            None => (default_dir.as_path(), true),
        };
        ensure_safe_output_dir(out, is_default)?;
        let audio = if is_url(input) {
            let downloads = out.join("downloads");
            if is_default {
                crate::fsutil::own_output_folder(Path::new(paths::OUT_DIR.as_str()), &downloads)
                    .map_err(|e| format!("OSError: {e}"))?;
            }
            if fsutil::is_link(&downloads) || fsutil::chosen_folder_leads_away(&downloads) {
                return Err(
                    "OSError: refusing to use symlinked or remote downloads directory".into(),
                );
            }
            self.downloader.download(input, &downloads, d)?
        } else {
            PathBuf::from(input)
        };
        let place = transcript_place(out, input, &audio);
        let transcript = place.path;
        if fsutil::is_link(&transcript) {
            return Err("OSError: refusing to use symlinked transcript path".into());
        }
        if std::fs::symlink_metadata(&transcript).is_ok_and(|m| m.is_file()) && !force {
            return Ok(transcript);
        }
        let model = model_name(&self.env);
        let prompt = initial_prompt
            .filter(|s| !s.is_empty())
            .unwrap_or(FALLBACK_PROMPT);
        d.stdout.push(format!(
            "  transcribing {} (model={model}) ...",
            audio.file_name().unwrap_or_default().to_string_lossy()
        ));
        let result = self.speech.transcribe(&audio, model, prompt)?;
        let lines: Vec<_> = result
            .segments
            .iter()
            .map(|s| s.trim_matches(whitespace))
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(record) = &place.record {
            paths::write_output_text(record, &place.mark).map_err(|e| format!("OSError: {e}"))?;
        }
        paths::write_output_text(&transcript, &lines.join("\n"))
            .map_err(|e| format!("OSError: {e}"))?;
        d.stdout.push(format!(
            "  transcript saved -> {} (lang={}, {} segments)",
            transcript.display(),
            result.language,
            lines.len()
        ));
        Ok(transcript)
    }
    pub fn transcribe_all(
        &self,
        inputs: &[String],
        output_dir: Option<&Path>,
        initial_prompt: Option<&str>,
        d: &mut Diagnostics,
    ) -> Vec<String> {
        inputs
            .iter()
            .filter_map(|input| {
                match self.transcribe(input, output_dir, initial_prompt, false, d) {
                    Ok(path) => Some(path.to_string_lossy().into_owned()),
                    Err(e) => {
                        let e = e.to_string();
                        let message = e
                            .split_once(": ")
                            .filter(|(kind, _)| kind.ends_with("Error"))
                            .map_or(e.as_str(), |(_, m)| m);
                        let shown_input = if is_url(input) {
                            security::redact_url(input)
                        } else {
                            input.clone()
                        };
                        d.stdout.push(format!(
                            "  warning: could not transcribe {shown_input}: {message}"
                        ));
                        None
                    }
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod transcript_name_tests {
    use super::*;

    struct Fixed;
    impl SpeechEngine for Fixed {
        fn transcribe(&self, path: &Path, _: &str, _: &str) -> Result<Transcript> {
            Ok(Transcript {
                segments: vec![fsutil::path_string(path)],
                language: "en".into(),
            })
        }
    }
    impl Downloader for Fixed {
        fn download(&self, _: &str, _: &Path, _: &mut Diagnostics) -> Result<PathBuf> {
            unreachable!()
        }
    }

    #[test]
    fn a_transcript_is_named_after_its_recording() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap();
        let out = top.join("transcripts");
        let runtime = Runtime {
            env: Environment::new(),
            speech: Arc::new(Fixed),
            downloader: Arc::new(Fixed),
        };
        let run = |name: &str, force: bool| {
            let audio = top.join(name);
            let path = runtime
                .transcribe(
                    audio.to_str().unwrap(),
                    Some(&out),
                    None,
                    force,
                    &mut Diagnostics::default(),
                )
                .unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            (path, text)
        };
        let text = |name: &str| fsutil::path_string(&top.join(name));
        assert_eq!(
            run("a/talk.mp3", false),
            (out.join("talk.txt"), text("a/talk.mp3"))
        );
        // Another recording of that name has a file of its own, and both
        // keep theirs.
        let (other, said) = run("b/talk.mp3", false);
        assert_ne!(other, out.join("talk.txt"));
        assert_eq!(said, text("b/talk.mp3"));
        assert_eq!(run("a/talk.mp3", false).0, out.join("talk.txt"));
        assert_eq!(run("b/talk.mp3", true).0, other);
        assert_eq!(
            run("a/talk.mp3", true),
            (out.join("talk.txt"), text("a/talk.mp3"))
        );
        // A transcript of an older version is used, not made again.
        std::fs::write(out.join("old.txt"), "made before").unwrap();
        assert_eq!(
            run("a/old.mp3", false),
            (out.join("old.txt"), "made before".into())
        );
    }
}
