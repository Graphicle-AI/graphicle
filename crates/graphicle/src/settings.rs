//! Workspace-owned inference configuration. Changes never rewrite a queued model fingerprint.
use crate::db::params;
use crate::{
    Error, Result, model,
    store::{Store, rows, s},
    string,
};
use serde_json::{Value, json};

fn ignore_db_profiles() -> bool {
    std::env::var("GRAPHICLE_IGNORE_DB_PROFILES")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn load_configuration(
    store: &Store,
    workspace: &str,
    base: &model::Config,
    strip_db_tokenizer: bool,
) -> Result<model::Config> {
    let mut config = base.clone().owned();
    for row in rows(
        &store.connect()?,
        "SELECT * FROM am_model_profiles WHERE workspace_id=? ORDER BY name",
        [workspace],
    )? {
        let name = s(&row, "name").to_string();
        let mut profile: model::Profile = serde_json::from_str(s(&row, "profile"))?;
        if strip_db_tokenizer {
            profile.tokenizer = None;
        }
        config.models.insert(name.clone(), profile);
        if row["is_default"] == 1 {
            config.default_model = Some(name.clone());
        }
        if row["is_embedding"] == 1 {
            config.embedding_model = Some(name);
        }
    }
    config.validate()?;
    Ok(config)
}

pub fn configuration(
    store: &Store,
    workspace: &str,
    base: &model::Config,
) -> Result<model::Config> {
    if ignore_db_profiles() {
        let config = base.clone().owned();
        config.validate()?;
        return Ok(config);
    }
    load_configuration(store, workspace, base, true)
}

pub fn scrub_configuration(
    store: &Store,
    workspace: &str,
    base: &model::Config,
) -> Result<model::Config> {
    load_configuration(store, workspace, base, false)
}
/// Whether the configuration of whoever runs this process sends the same
/// variable's key to the same address as `profile` does. The key then goes
/// where they send it themselves.
pub(crate) fn operators_own(base: &model::Config, profile: &model::Profile) -> bool {
    base.models.values().any(|own| {
        own.key_env == profile.key_env
            && own.base_url == profile.base_url
            && own.protocol == profile.protocol
    })
}
/// The key of `profile`, a profile of the workspace's [`configuration`] over
/// `base`: a saved credential, or the environment variable that a profile of
/// `base` names ([`operators_own`]). `None` for a profile without a key.
pub fn credential(
    store: &Store,
    workspace: &str,
    base: &model::Config,
    profile: &model::Profile,
) -> Result<Option<String>> {
    let Some(reference) = profile.key_env.as_deref() else {
        return Ok(None);
    };
    if !crate::vault::saved(reference) && operators_own(base, profile) {
        return crate::vault::environment(reference).map(Some);
    }
    store.resolve_credential(workspace, reference).map(Some)
}
pub fn status(store: &Store, workspace: &str, token: &str, base: &model::Config) -> Result<Value> {
    store.authorized_read(workspace, token, "read", |_, _| Ok(()))?;
    let config = configuration(store, workspace, base)?;
    let mut value = config.status();
    for item in value["models"].as_array_mut().unwrap() {
        let profile = &config.models[s(item, "name")];
        item["credentials_available"] = json!(credential(store, workspace, base, profile).is_ok());
    }
    Ok(value)
}
pub fn configure(
    store: &Store,
    workspace: &str,
    token: &str,
    base: &model::Config,
    args: &Value,
) -> Result<Value> {
    configure_with_hosted(store, workspace, token, base, args, false)
}

pub fn configure_with_hosted(
    store: &Store,
    workspace: &str,
    token: &str,
    base: &model::Config,
    args: &Value,
    hosted: bool,
) -> Result<Value> {
    store.authorized_read(workspace, token, "admin", |_, _| Ok(()))?;
    let name = string(args, "name", 100)?;
    let profile: model::Profile = serde_json::from_value(args["profile"].clone())?;
    if profile.tokenizer.is_some() {
        return Err(Error::bad(
            "Workspace model profiles cannot configure tokenizer paths",
        ));
    }
    if hosted {
        if profile.protocol == "local_onnx" {
            crate::local_inference::validate_for_hosted(&profile)?;
        } else {
            let _ = model::provider_url_for(&profile.base_url, profile.key_env.is_some(), true)?;
        }
    }
    credential(store, workspace, base, &profile)?;
    let mut config = configuration(store, workspace, base)?;
    config.models.insert(name.into(), profile.clone());
    config.validate()?;
    if args["embedding"] == true && profile.protocol == "anthropic" {
        return Err(Error::bad("Use a separate provider for embeddings"));
    }
    store.authorized(workspace,token,"admin",|db,_|{
        if args["default"]==true{db.execute("UPDATE am_model_profiles SET is_default=0 WHERE workspace_id=?",[workspace])?;}
        if args["embedding"]==true{db.execute("UPDATE am_model_profiles SET is_embedding=0 WHERE workspace_id=?",[workspace])?;}
        db.execute("INSERT INTO am_model_profiles VALUES(?,?,?,?,?) ON CONFLICT(workspace_id,name) DO UPDATE SET profile=excluded.profile,is_default=excluded.is_default,is_embedding=excluded.is_embedding",params![workspace,name,serde_json::to_string(&profile)?,args["default"]==true,args["embedding"]==true])?;
        Ok(json!({"configured":name,"effective":"new inference calls; queued jobs keep their original fingerprint"}))
    })
}
