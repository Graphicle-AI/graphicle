// Adapted from Graphify 0.9.133 (93060102), Apache-2.0; see NOTICE.md.
// Upstream: graphify/transcribe.py
//! Native inference and the separately installed yt-dlp media downloader.
use crate::{
    Result,
    build::Diagnostics,
    fsutil, llm_config, process, security,
    transcribe::{Downloader, Environment, SpeechEngine, Transcript},
};
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
    time::Duration,
};

pub static MODELS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("assets/transcribe/models.json"))
        .expect("checked model catalogue")
});
pub fn audio_stem(url: &str) -> String {
    format!("yt_{:.12}", format!("{:x}", Sha1::digest(url.as_bytes())))
}
pub fn cached_audio(url: &str, out: &Path) -> Option<PathBuf> {
    let stem = audio_stem(url);
    [".m4a", ".opus", ".mp3", ".ogg", ".wav", ".webm"]
        .iter()
        .map(|ext| out.join(format!("{stem}{ext}")))
        .find(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
}
fn ensure_safe_download_dir(out: &Path) -> Result<()> {
    if fsutil::chosen_folder_leads_away(out) {
        return Err("OSError: refusing to use remote download directory".into());
    }
    if !out.is_absolute() {
        if out
            .ancestors()
            .take_while(|p| !p.as_os_str().is_empty())
            .any(fsutil::is_link)
        {
            return Err("OSError: refusing to use symlinked download directory".into());
        }
    } else if fsutil::is_link(out) {
        return Err("OSError: refusing to use symlinked download directory".into());
    }
    std::fs::create_dir_all(out).map_err(|e| format!("OSError: {e}"))?;
    if fsutil::is_link(out) || fsutil::chosen_folder_leads_away(out) {
        return Err("OSError: refusing to use symlinked or remote download directory".into());
    }
    Ok(())
}
/// The variables that name a proxy.
const PROXIES: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];
pub struct NativeDownloader {
    pub env: Environment,
}
impl Downloader for NativeDownloader {
    fn download(&self, url: &str, out: &Path, d: &mut Diagnostics) -> Result<PathBuf> {
        // Preserve validation before both dependency discovery and cached reuse.
        security::validate_url(url)?;
        let configured = self
            .env
            .get("GRAPHICLE_YT_DLP")
            .map(String::as_str)
            .unwrap_or("yt-dlp");
        let executable = llm_config::executable(configured, &self.env).ok_or(
            "ImportError: URL audio download requires the yt-dlp executable. Install yt-dlp or set GRAPHICLE_YT_DLP."
        )?;
        ensure_safe_download_dir(out)?;
        if let Some(path) = cached_audio(url, out) {
            d.stdout.push(format!(
                "  cached audio: {}",
                path.file_name().unwrap().to_string_lossy()
            ));
            return Ok(path);
        }
        let stem = audio_stem(url);
        let template = format!("{stem}.%(ext)s");
        let max_bytes = llm_config::resolve_nonnegative(
            &self.env,
            "GRAPHICLE_MAX_AUDIO_DOWNLOAD_BYTES",
            512 * 1024 * 1024,
            true,
        )
        .max(1024 * 1024);
        d.stdout.push(format!(
            "  downloading audio: {} ...",
            security::redact_url(url)
                .chars()
                .take(80)
                .collect::<String>()
        ));
        // Not in the working folder: on Windows the helpers yt-dlp starts by
        // name would be looked for there first (see `agent_cli`).
        let executable = std::path::absolute(executable).map_err(|e| format!("OSError: {e}"))?;
        let resolved_out = fsutil::resolve_missing(out).map_err(|e| format!("OSError: {e}"))?;
        let place = crate::agent_cli::Place::new().map_err(|e| format!("OSError: {e}"))?;
        let mut command = Command::new(executable);
        place.enter(&mut command);
        // A proxy that the user set in the environment is used, as in a call
        // of yt-dlp by hand; one that only the system's settings name is not.
        let set = |key: &str| self.env.get(key).filter(|value| !value.trim().is_empty());
        let proxied = PROXIES.iter().any(|key| set(key).is_some());
        for key in PROXIES.iter().chain(&["NO_PROXY", "no_proxy"]) {
            match set(key).filter(|_| proxied) {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command.args([
            "--ignore-config",
            "--quiet",
            "--no-warnings",
            "--no-progress",
            "--no-playlist",
        ]);
        if !proxied {
            command.args(["--proxy", ""]);
        }
        let result = process::capture(
            command
                .arg("--max-filesize")
                .arg(max_bytes.to_string())
                .args(["--format", "bestaudio[ext=m4a]/bestaudio/best", "--paths"])
                .arg(&resolved_out)
                .args([
                    "--output",
                    &template,
                    "--print-json",
                    "--no-simulate",
                    "--",
                    url,
                ]),
            Duration::from_secs(900),
        )
        .map_err(|e| format!("OSError: yt-dlp: {e}"))?;
        if !result.success {
            let err_text = security::redact_secrets(&String::from_utf8_lossy(&result.stderr));
            return Err(format!(
                "RuntimeError: yt-dlp failed: {}",
                err_text.trim().chars().take(2000).collect::<String>()
            )
            .into());
        }
        let info: Value = serde_json::from_slice(&result.stdout)
            .map_err(|e| format!("RuntimeError: invalid yt-dlp metadata: {e}"))?;
        let ext = info["ext"].as_str().unwrap_or("m4a");
        if ext.is_empty() || !ext.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err("RuntimeError: invalid audio extension in yt-dlp metadata".into());
        }
        let path = out.join(format!("{stem}.{ext}"));
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return Ok(path);
        }
        let stem_dot = format!("{stem}.");
        for entry in std::fs::read_dir(out).map_err(|e| format!("OSError: {e}"))? {
            let entry = entry.map_err(|e| format!("OSError: {e}"))?;
            if !entry
                .file_type()
                .is_ok_and(|ft| !ft.is_symlink() && ft.is_file())
            {
                continue;
            }
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(&stem_dot) {
                continue;
            }
            if [".part", ".ytdl", ".info.json", ".tmp", ".temp", ".txt"]
                .iter()
                .any(|bad| name.ends_with(bad))
            {
                continue;
            }
            return Ok(path);
        }
        Err("RuntimeError: yt-dlp reported success without a downloaded audio file".into())
    }
}
pub fn model_cache(env: &Environment) -> PathBuf {
    if let Some(path) = env
        .get("GRAPHICLE_WHISPER_CACHE")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(path);
    }
    let xdg = env
        .get("XDG_CACHE_HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    if let Some(base) = xdg {
        return base.join("graphicle").join("whisper");
    }
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .filter(|p| p.is_absolute());
    if let Some(home) = home {
        return home.join(".cache").join("graphicle").join("whisper");
    }
    shared_temp_cache()
}
fn shared_temp_cache() -> PathBuf {
    #[cfg(unix)]
    {
        std::env::temp_dir().join(format!("graphicle-whisper-{}", nix::unistd::geteuid()))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("graphicle-whisper")
    }
}
fn create_private_dir(dir: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(format!("OSError: {e}").into()),
    }
}
/// The cache in the shared temporary folder, used where no home folder is
/// known, is a folder of this user's own that others cannot write in.
fn check_shared_temp_cache(dir: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(dir).map_err(|e| format!("OSError: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "OSError: refusing symlink or non-directory Whisper cache {}",
            dir.display()
        )
        .into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != nix::unistd::geteuid().as_raw() {
            return Err(format!(
                "OSError: refusing Whisper cache directory not owned by current user: {}",
                dir.display()
            )
            .into());
        }
        if meta.mode() & 0o077 != 0 {
            return Err(format!(
                "OSError: refusing overly permissive Whisper cache directory: {}",
                dir.display()
            )
            .into());
        }
    }
    Ok(())
}
/// Make the cache folder. One the user has may be a link, shared with a
/// group or owned by another user: every model in it is taken only when its
/// SHA-256 is the pinned one.
fn ensure_cache_dir(dir: &Path) -> Result<()> {
    if fsutil::chosen_folder_leads_away(dir) {
        return Err("OSError: refusing remote Whisper cache directory".into());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("OSError: {e}"))?;
    }
    create_private_dir(dir)?;
    if dir == shared_temp_cache() {
        check_shared_temp_cache(dir)?;
    }
    Ok(())
}
fn catalogue_name(name: &str) -> &str {
    match name {
        "large" => "large-v3",
        "turbo" => "large-v3-turbo",
        _ => name,
    }
}
pub fn model_path(name: &str, env: &Environment) -> Result<PathBuf> {
    let catalogue = catalogue_name(name);
    let entry = &MODELS["models"][catalogue];
    if entry.is_null() {
        let path = Path::new(name);
        if (name.contains(std::path::MAIN_SEPARATOR) || name.contains('/'))
            && fsutil::open_local(path).is_ok_and(|f| f.metadata().is_ok_and(|m| m.is_file()))
        {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "ValueError: unknown native Whisper model {catalogue:?}; use a model name or a local GGML .bin file"
        ).into());
    }
    let name = catalogue;
    let directory = model_cache(env);
    let path = directory.join(format!("ggml-{name}.bin"));
    let expected_bytes = entry["bytes"].as_u64().unwrap();
    let expected_hash = entry["sha256"].as_str().unwrap();
    if directory == shared_temp_cache() && std::fs::symlink_metadata(&directory).is_ok() {
        check_shared_temp_cache(&directory)?;
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        verify_model(&path, expected_bytes, expected_hash)?;
        return Ok(path);
    }
    if llm_config::yes(env, "GRAPHICLE_WHISPER_OFFLINE") {
        return Err(format!(
            "FileNotFoundError: native Whisper model is not cached at {}; offline mode prevents downloading",
            path.display()
        ).into());
    }
    ensure_cache_dir(&directory)?;
    let url = format!(
        "https://huggingface.co/{}/resolve/{}/ggml-{name}.bin",
        MODELS["repository"].as_str().unwrap(),
        MODELS["revision"].as_str().unwrap()
    );
    let mut temp =
        tempfile::NamedTempFile::new_in(&directory).map_err(|e| format!("OSError: {e}"))?;
    download_model(&url, expected_bytes, expected_hash, temp.as_file_mut())?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|e| format!("OSError: {e}"))?;
    if let Err(err) = temp.persist(&path) {
        if std::fs::symlink_metadata(&path).is_ok()
            && verify_model(&path, expected_bytes, expected_hash).is_ok()
        {
            return Ok(path);
        }
        return Err(format!("OSError: {}", err.error).into());
    }
    Ok(path)
}
fn verify_model_file(file: &mut std::fs::File, path: &Path, bytes: u64, hash: &str) -> Result<()> {
    let meta = file.metadata().map_err(|e| format!("OSError: {e}"))?;
    if !meta.is_file() || meta.len() != bytes {
        return Err(format!(
            "ValueError: cached Whisper model {} has the wrong size; remove the damaged cache file",
            path.display()
        )
        .into());
    }
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("OSError: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > bytes {
            return Err(format!(
                "ValueError: cached Whisper model {} has the wrong size; remove the damaged cache file",
                path.display()
            )
            .into());
        }
        digest.update(&buffer[..n]);
    }
    if total != bytes || format!("{:x}", digest.finalize()) != hash {
        return Err(format!(
            "ValueError: cached Whisper model {} failed SHA-256 verification",
            path.display()
        )
        .into());
    }
    Ok(())
}
fn verify_model(path: &Path, bytes: u64, hash: &str) -> Result<()> {
    let mut file = fsutil::open_local(path).map_err(|e| format!("OSError: {e}"))?;
    verify_model_file(&mut file, path, bytes, hash)
}
fn download_model(url: &str, bytes: u64, hash: &str, target: &mut impl Write) -> Result<()> {
    let mut digest = Sha256::new();
    let total = security::safe_fetch_stream_with(
        url,
        bytes,
        Duration::from_secs(1800),
        true,
        &security::SystemResolver,
        &mut security::PinnedHttpTransport,
        |chunk| {
            digest.update(chunk);
            target
                .write_all(chunk)
                .map_err(|e| crate::Error::from(format!("OSError: {e}")))
        },
    )?;
    if total != bytes || format!("{:x}", digest.finalize()) != hash {
        return Err(
            "ValueError: downloaded Whisper model failed its pinned size/SHA-256 check".into(),
        );
    }
    Ok(())
}
#[cfg(feature = "transcription")]
fn load_verified_model_bytes(name: &str, env: &Environment) -> Result<Vec<u8>> {
    let path = model_path(name, env)?;
    let catalogue = catalogue_name(name);
    let entry = &MODELS["models"][catalogue];
    let file = fsutil::open_local(&path).map_err(|e| format!("OSError: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("OSError: {e}"))?;
    if !meta.is_file() {
        return Err(format!(
            "OSError: Whisper model {} is not a regular file",
            path.display()
        )
        .into());
    }
    const MAX_CUSTOM_MODEL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
    if entry.is_null() {
        if meta.len() > MAX_CUSTOM_MODEL_BYTES {
            return Err("ValueError: custom Whisper model exceeds size limit".into());
        }
        let mut bytes = Vec::new();
        file.take(MAX_CUSTOM_MODEL_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("OSError: {e}"))?;
        if bytes.len() as u64 > MAX_CUSTOM_MODEL_BYTES {
            return Err("ValueError: custom Whisper model exceeds size limit".into());
        }
        return Ok(bytes);
    }
    let expected_bytes = entry["bytes"].as_u64().unwrap();
    let expected_hash = entry["sha256"].as_str().unwrap();
    if meta.len() != expected_bytes {
        return Err(format!(
            "ValueError: cached Whisper model {} has the wrong size; remove the damaged cache file",
            path.display()
        )
        .into());
    }
    let mut bytes = Vec::new();
    let _ = bytes.try_reserve_exact(usize::try_from(expected_bytes).unwrap_or(0));
    file.take(expected_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("OSError: {e}"))?;
    if bytes.len() as u64 != expected_bytes
        || format!("{:x}", Sha256::digest(&bytes)) != expected_hash
    {
        return Err(format!(
            "ValueError: cached Whisper model {} failed SHA-256 verification",
            path.display()
        )
        .into());
    }
    Ok(bytes)
}
pub struct NativeSpeech {
    pub env: Environment,
}
#[cfg(feature = "transcription")]
struct Deadline {
    started: std::time::Instant,
    limit: Duration,
}
#[cfg(feature = "transcription")]
unsafe extern "C" fn deadline_reached(data: *mut std::ffi::c_void) -> bool {
    if data.is_null() {
        return false;
    }
    // The immutable boxed deadline outlives the synchronous state.full call.
    let deadline = unsafe { &*data.cast::<Deadline>() };
    deadline.started.elapsed() > deadline.limit
}
impl SpeechEngine for NativeSpeech {
    fn transcribe(&self, audio: &Path, model: &str, prompt: &str) -> Result<Transcript> {
        #[cfg(feature = "transcription")]
        {
            self.infer(audio, model, prompt)
        }
        #[cfg(not(feature = "transcription"))]
        {
            let _ = (audio, model, prompt);
            Err("ImportError: this native build omits transcription; rebuild with the transcription feature".into())
        }
    }
}
#[cfg(feature = "transcription")]
impl NativeSpeech {
    fn infer(&self, audio: &Path, model: &str, prompt: &str) -> Result<Transcript> {
        use std::ffi::OsString;
        use std::io::BufReader;
        use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
        if prompt.contains('\0') {
            return Err("ValueError: Whisper initial prompt contains a null byte".into());
        }
        if fsutil::is_link(audio) {
            return Err(
                format!("OSError: refusing symlinked audio file {}", audio.display()).into(),
            );
        }
        let mut audio_file = fsutil::open_local(audio)
            .map_err(|_| format!("FileNotFoundError: {}", audio.display()))?;
        if !audio_file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(format!("FileNotFoundError: {}", audio.display()).into());
        }
        let mut head = [0u8; 512];
        let head_len = audio_file.read(&mut head).unwrap_or(0);
        let head_str = String::from_utf8_lossy(&head[..head_len]);
        let trimmed = head_str.trim_start();
        if trimmed.starts_with("#EXTM3U")
            || trimmed.starts_with("<MPD")
            || trimmed.starts_with("ffconcat")
        {
            return Err("ValueError: playlist/manifest media inputs are not allowed".into());
        }
        drop(audio_file);
        let resolved_audio = fsutil::resolve_missing(audio).map_err(|e| format!("OSError: {e}"))?;
        let mut file_input = OsString::from("file:");
        file_input.push(resolved_audio.as_os_str());
        let ffmpeg = self
            .env
            .get("GRAPHICLE_FFMPEG")
            .map(String::as_str)
            .unwrap_or("ffmpeg");
        let executable = llm_config::executable(ffmpeg, &self.env).ok_or(
            "ImportError: native audio decoding requires ffmpeg; install it or set GRAPHICLE_FFMPEG",
        )?;
        let temporary = tempfile::tempdir().map_err(|e| format!("OSError: {e}"))?;
        let raw = temporary.path().join("audio.f32le");
        let limit =
            llm_config::resolve_nonnegative(&self.env, "GRAPHICLE_MAX_AUDIO_SECONDS", 14400, true)
                .min(86400) as u64
                * 16000
                * 4;
        // File output keeps the subprocess pipe bounded. Crossing the explicit
        // capacity fails below; it never silently becomes a shortened transcript.
        let result = process::capture(
            Command::new(executable)
                .args([
                    "-v",
                    "error",
                    "-nostdin",
                    "-y",
                    "-protocol_whitelist",
                    "file",
                    "-i",
                ])
                .arg(&file_input)
                .args([
                    "-vn",
                    "-ac",
                    "1",
                    "-ar",
                    "16000",
                    "-f",
                    "f32le",
                    "-acodec",
                    "pcm_f32le",
                    "-fs",
                ])
                .arg((limit + 4).to_string())
                .arg(&raw),
            Duration::from_secs(900),
        )
        .map_err(|e| format!("OSError: ffmpeg: {e}"))?;
        if !result.success {
            return Err(format!(
                "RuntimeError: ffmpeg failed: {}",
                security::redact_secrets(&String::from_utf8_lossy(&result.stderr))
                    .trim()
                    .chars()
                    .take(2000)
                    .collect::<String>()
            )
            .into());
        }
        let raw_file = fsutil::open_no_follow(&raw).map_err(|e| format!("OSError: {e}"))?;
        let raw_meta = raw_file.metadata().map_err(|e| format!("OSError: {e}"))?;
        if !raw_meta.is_file() {
            return Err("ValueError: decoded audio is not a regular file".into());
        }
        let size = raw_meta.len();
        if size > limit {
            return Err("ValueError: decoded audio exceeds GRAPHICLE_MAX_AUDIO_SECONDS; no transcript was written".into());
        }
        if size == 0 {
            return Err("ValueError: audio contains no decodable samples".into());
        }
        if size % 4 != 0 {
            return Err("ValueError: invalid decoded audio".into());
        }
        let mut samples = Vec::new();
        let _ = samples.try_reserve_exact(usize::try_from(size / 4).unwrap_or(0));
        let mut reader =
            BufReader::with_capacity(64 * 1024, raw_file.take(limit.saturating_add(4)));
        let mut sample_buf = [0u8; 4];
        let mut bytes_read = 0u64;
        loop {
            match reader.read_exact(&mut sample_buf) {
                Ok(()) => {
                    bytes_read += 4;
                    if bytes_read > limit {
                        return Err("ValueError: decoded audio exceeds GRAPHICLE_MAX_AUDIO_SECONDS; no transcript was written".into());
                    }
                    let sample = f32::from_le_bytes(sample_buf);
                    if !sample.is_finite() {
                        return Err("ValueError: decoded audio contains nonfinite samples".into());
                    }
                    samples.push(sample);
                }
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    if bytes_read != size {
                        return Err("ValueError: invalid decoded audio".into());
                    }
                    break;
                }
                Err(e) => return Err(format!("OSError: {e}").into()),
            }
        }
        drop(reader);
        drop(temporary);
        let model_bytes = load_verified_model_bytes(model, &self.env)?;
        let mut context_params = WhisperContextParameters::default();
        context_params.use_gpu(false);
        let context = WhisperContext::new_from_buffer_with_params(&model_bytes, context_params)
            .map_err(|e| format!("RuntimeError: could not load native Whisper model: {e}"))?;
        drop(model_bytes);
        let mut state = context
            .create_state()
            .map_err(|e| format!("RuntimeError: {e}"))?;
        let mut params = FullParams::new(SamplingStrategy::BeamSearch {
            beam_size: 5,
            patience: -1.0,
        });
        params.set_language(None);
        params.set_translate(false);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_initial_prompt(prompt);
        params.set_n_threads(
            llm_config::resolve_nonnegative(
                &self.env,
                "GRAPHICLE_WHISPER_THREADS",
                std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as i64,
                true,
            )
            .min(256) as i32,
        );
        let deadline = Box::new(Deadline {
            started: std::time::Instant::now(),
            limit: Duration::from_secs(llm_config::resolve_nonnegative(
                &self.env,
                "GRAPHICLE_TRANSCRIBE_TIMEOUT",
                7200,
                true,
            ) as u64),
        });
        // whisper-rs 0.16's safe abort adapter casts a boxed trait object to
        // the closure's concrete type. Use its documented raw callback instead,
        // keeping ownership here and retaining the precise pointer type.
        unsafe {
            params.set_abort_callback(Some(deadline_reached));
            params.set_abort_callback_user_data((&*deadline as *const Deadline).cast_mut().cast());
        }
        state
            .full(params, &samples)
            .map_err(|e| format!("RuntimeError: native Whisper transcription failed: {e}"))?;
        Ok(Transcript {
            segments: state.as_iter().map(|s| s.to_string()).collect(),
            language: whisper_rs::get_lang_str(state.full_lang_id_from_state())
                .unwrap_or("unknown")
                .into(),
        })
    }
}
