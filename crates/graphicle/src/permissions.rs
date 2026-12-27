//! Intersect explicit local sharing with current provider-side membership:
//! the read-time enforcement of `permission_mode: provider`. It fails closed
//! when a document's provider permissions are missing, incomplete or older
//! than the connector allows, for example in a store whose provider
//! permissions no installed extension keeps current.
use crate::db::{Connection, params};
use crate::{
    Result,
    store::{Principal, rows, s},
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Hoisted provider identities, emails and domains for one `(workspace, provider, principal)`
/// so [`crate::memory::connector_documents`] evaluates provider ACLs across many documents
/// without N+1 database queries.
pub struct ProviderMatcher {
    is_owner: bool,
    external_ids: HashSet<String>,
    emails: HashSet<String>,
    domains: HashSet<String>,
}

impl ProviderMatcher {
    pub fn load(db: &Connection, workspace: &str, provider: &str, p: &Principal) -> Result<Self> {
        if p.role == "owner" {
            return Ok(Self {
                is_owner: true,
                external_ids: HashSet::new(),
                emails: HashSet::new(),
                domains: HashSet::new(),
            });
        }
        let external_ids: HashSet<String> = rows(
            db,
            "SELECT external_id FROM am_provider_identities WHERE workspace_id=? AND provider=? AND credential_id=?",
            params![workspace, provider, p.credential],
        )?
        .into_iter()
        .map(|row| s(&row, "external_id").to_string())
        .collect();
        let mut emails = HashSet::new();
        let mut domains = HashSet::new();
        if !external_ids.is_empty() {
            let mut accounts = rows(
                db,
                "SELECT external_id,email FROM am_oauth_accounts WHERE workspace_id=? AND provider=? AND state='active'",
                params![workspace, provider],
            )?;
            accounts.extend(rows(
                db,
                "SELECT external_id,email FROM am_provider_emails WHERE workspace_id=? AND provider=?",
                params![workspace, provider],
            )?);
            for account in accounts {
                if external_ids.contains(s(&account, "external_id")) {
                    let email = s(&account, "email").to_lowercase();
                    if !email.is_empty() {
                        if let Some((_, domain)) = email.rsplit_once('@') {
                            domains.insert(domain.to_string());
                        }
                        emails.insert(email);
                    }
                }
            }
        }
        Ok(Self {
            is_owner: false,
            external_ids,
            emails,
            domains,
        })
    }

    pub fn allows(&self, permission: &Value, max_age: i64) -> bool {
        if permission["complete"] != true {
            return false;
        }
        let fresh = permission["checked_at"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .is_some_and(|t| {
                (0..=max_age).contains(&chrono::Utc::now().signed_duration_since(t).num_seconds())
            });
        if !fresh {
            return false;
        }
        if self.is_owner {
            return true;
        }
        for grant in permission["principals"].as_array().into_iter().flatten() {
            if grant["type"] == "anyone" {
                return true;
            }
            if grant["type"] == "user"
                && grant["id"]
                    .as_str()
                    .is_some_and(|id| self.external_ids.contains(id))
            {
                return true;
            }
            if grant["type"] == "email"
                && grant["email"]
                    .as_str()
                    .is_some_and(|e| self.emails.contains(&e.to_lowercase()))
            {
                return true;
            }
            if grant["type"] == "domain"
                && grant["domain"]
                    .as_str()
                    .is_some_and(|d| self.domains.contains(&d.to_lowercase()))
            {
                return true;
            }
        }
        false
    }
}

/// Hoist all provider matchers for `(workspace, principal)` once per call.
pub struct WorkspacePermissions {
    is_owner: bool,
    by_provider: HashMap<String, ProviderMatcher>,
}

impl WorkspacePermissions {
    pub fn load(db: &Connection, workspace: &str, p: &Principal) -> Result<Self> {
        if p.role == "owner" {
            return Ok(Self {
                is_owner: true,
                by_provider: HashMap::new(),
            });
        }
        let mut by_provider_ids: HashMap<String, HashSet<String>> = HashMap::new();
        for row in rows(
            db,
            "SELECT provider,external_id FROM am_provider_identities WHERE workspace_id=? AND credential_id=?",
            params![workspace, p.credential],
        )? {
            by_provider_ids
                .entry(s(&row, "provider").to_string())
                .or_default()
                .insert(s(&row, "external_id").to_string());
        }
        let mut by_provider: HashMap<String, ProviderMatcher> = HashMap::new();
        if !by_provider_ids.is_empty() {
            let mut accounts = rows(
                db,
                "SELECT provider,external_id,email FROM am_oauth_accounts WHERE workspace_id=? AND state='active'",
                [workspace],
            )?;
            accounts.extend(rows(
                db,
                "SELECT provider,external_id,email FROM am_provider_emails WHERE workspace_id=?",
                [workspace],
            )?);
            let mut provider_emails: HashMap<String, (HashSet<String>, HashSet<String>)> =
                HashMap::new();
            for account in accounts {
                let provider = s(&account, "provider");
                if by_provider_ids
                    .get(provider)
                    .is_some_and(|ids| ids.contains(s(&account, "external_id")))
                {
                    let email = s(&account, "email").to_lowercase();
                    if !email.is_empty() {
                        let entry = provider_emails.entry(provider.to_string()).or_default();
                        if let Some((_, domain)) = email.rsplit_once('@') {
                            entry.1.insert(domain.to_string());
                        }
                        entry.0.insert(email);
                    }
                }
            }
            for (provider, external_ids) in by_provider_ids {
                let (emails, domains) = provider_emails.remove(&provider).unwrap_or_default();
                by_provider.insert(
                    provider,
                    ProviderMatcher {
                        is_owner: false,
                        external_ids,
                        emails,
                        domains,
                    },
                );
            }
        }
        Ok(Self {
            is_owner: false,
            by_provider,
        })
    }

    pub fn allows(&self, provider: &str, permission: &Value, max_age: i64) -> bool {
        if self.is_owner {
            return ProviderMatcher {
                is_owner: true,
                external_ids: HashSet::new(),
                emails: HashSet::new(),
                domains: HashSet::new(),
            }
            .allows(permission, max_age);
        }
        match self.by_provider.get(provider) {
            Some(matcher) => matcher.allows(permission, max_age),
            None => ProviderMatcher {
                is_owner: false,
                external_ids: HashSet::new(),
                emails: HashSet::new(),
                domains: HashSet::new(),
            }
            .allows(permission, max_age),
        }
    }
}

/// Whether `p` may read a document whose provider permissions are
/// `permission`. `provider` is the provider of the verified identities and
/// connected accounts the principals name
/// (`connectors::identity_provider`, Atlassian for Jira and Confluence).
pub fn allows(
    db: &Connection,
    workspace: &str,
    provider: &str,
    permission: &Value,
    p: &Principal,
    max_age: i64,
) -> Result<bool> {
    if permission["complete"] != true {
        return Ok(false);
    }
    Ok(ProviderMatcher::load(db, workspace, provider, p)?.allows(permission, max_age))
}
