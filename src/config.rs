//! Configuration, credential loading, atomic persistence, and path confinement.

use crate::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Origin of the resolved GitHub account credential (`FR-011`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSourceKind {
    CopilotEnv,
    CopilotSecretFile,
    SavedDeviceFile,
    AmbientGithubEnv,
}

/// Resolved GitHub account credential paired with its source (`FR-011`).
///
/// The raw `token` is redacted in `Debug` output and never logged or returned
/// in HTTP responses.
#[derive(Clone)]
pub struct AccountCredentialSource {
    pub token: String,
    pub source: CredentialSourceKind,
}

impl fmt::Debug for AccountCredentialSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountCredentialSource")
            .field("token", &"[REDACTED]")
            .field("source", &self.source)
            .finish()
    }
}

/// Container-safe optional home directory lookup (`FR-015`).
pub fn optional_home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    dirs::home_dir()
}

/// Container-safe optional cache directory lookup (`FR-015`).
pub fn optional_cache_dir() -> Option<PathBuf> {
    dirs::cache_dir().or_else(|| optional_home_dir().map(|h| h.join(".cache")))
}

/// Optional path to the saved GitHub device-flow token file.
pub fn optional_token_path() -> Option<PathBuf> {
    if let Some(custom) = std::env::var_os("COPILOT_TOKEN_PATH") {
        if !custom.is_empty() {
            return Some(PathBuf::from(custom));
        }
    }
    optional_home_dir().map(|h| h.join(".local/share/copilot-api-proxy/github_token"))
}

/// Get the path to the GitHub token file, returning `Error::Config` if no
/// home directory or `COPILOT_TOKEN_PATH` is available.
pub fn token_path() -> Result<PathBuf, Error> {
    optional_token_path().ok_or_else(|| {
        Error::Config(
            "Unable to determine token path: HOME is not set (set COPILOT_TOKEN_PATH or COPILOT_GITHUB_TOKEN)".into(),
        )
    })
}

fn read_trimmed_non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Read a secret from a file path, trimming whitespace (`FR-009`, `FR-011`).
pub fn read_secret_file(path: &Path, label: &str) -> Result<String, Error> {
    let raw = fs::read_to_string(path).map_err(|e| {
        Error::Config(format!(
            "Failed to read {label} secret file at {}: {e}",
            path.display()
        ))
    })?;
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err(Error::Config(format!(
            "{label} secret file at {} is empty",
            path.display()
        )));
    }
    Ok(trimmed)
}

/// Load GitHub Copilot account credential following strict 4-step precedence (`FR-011`):
/// 1. `COPILOT_GITHUB_TOKEN` env var
/// 2. `COPILOT_GITHUB_TOKEN_FILE` mounted secret file
/// 3. Saved device-flow file (`COPILOT_TOKEN_PATH` or `~/.local/share/copilot-api-proxy/github_token`)
/// 4. Ambient `GITHUB_TOKEN` env var fallback
pub fn load_github_credential() -> Result<AccountCredentialSource, Error> {
    resolve_github_credential_with(
        read_trimmed_non_empty_env("COPILOT_GITHUB_TOKEN"),
        read_trimmed_non_empty_env("COPILOT_GITHUB_TOKEN_FILE").as_deref(),
        optional_token_path().as_deref(),
        read_trimmed_non_empty_env("GITHUB_TOKEN"),
    )
}

pub fn resolve_github_credential_with(
    copilot_env: Option<String>,
    copilot_file: Option<&str>,
    saved_file: Option<&Path>,
    ambient_github_env: Option<String>,
) -> Result<AccountCredentialSource, Error> {
    if let Some(token) = copilot_env.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        return Ok(AccountCredentialSource {
            token,
            source: CredentialSourceKind::CopilotEnv,
        });
    }

    if let Some(file_path) = copilot_file.map(str::trim).filter(|s| !s.is_empty()) {
        let token = read_secret_file(Path::new(file_path), "COPILOT_GITHUB_TOKEN_FILE")?;
        return Ok(AccountCredentialSource {
            token,
            source: CredentialSourceKind::CopilotSecretFile,
        });
    }

    if let Some(path) = saved_file
        && let Ok(raw) = fs::read_to_string(path)
    {
        let token = raw.trim().to_string();
        if !token.is_empty() {
            return Ok(AccountCredentialSource {
                token,
                source: CredentialSourceKind::SavedDeviceFile,
            });
        }
    }

    if let Some(token) = ambient_github_env
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Ok(AccountCredentialSource {
            token,
            source: CredentialSourceKind::AmbientGithubEnv,
        });
    }

    let hint_path = saved_file
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unset HOME>".to_string());
    Err(Error::Config(format!(
        "GitHub Copilot token not found (checked COPILOT_GITHUB_TOKEN, COPILOT_GITHUB_TOKEN_FILE, {hint_path}, and GITHUB_TOKEN). Run `copilot-api-proxy auth` or set COPILOT_GITHUB_TOKEN."
    )))
}

/// Load GitHub token string using `load_github_credential()`.
pub fn load_github_token() -> Result<String, Error> {
    load_github_credential().map(|c| c.token)
}

/// Ensure parent directory for the given token file exists with mode `0700` (`FR-012`).
pub fn ensure_token_dir_for(path: &Path) -> Result<(), Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        fs::set_permissions(parent, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Ensure default token directory exists with secure permissions (`0700`).
pub fn ensure_token_dir() -> Result<(), Error> {
    let path = token_path()?;
    ensure_token_dir_for(&path)
}

/// Atomically write token file with owner-only `0600` permissions from initial creation (`FR-012`).
pub fn write_token(path: &Path, token: &str) -> Result<(), Error> {
    ensure_token_dir_for(path)?;

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("github_token");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", uuid::Uuid::new_v4()));

    let write_result = (|| -> Result<(), Error> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::set_permissions(&tmp_path, Permissions::from_mode(0o600))?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    write_result
}

/// Load VS Code device ID from env, system path, or ephemeral UUID (`FR-015`).
///
/// Never panics if home/cache directories are absent or read-only in containers.
pub fn load_vscode_device_id() -> String {
    if let Some(id) = read_trimmed_non_empty_env("COPILOT_DEVICE_ID") {
        return id;
    }
    load_or_generate_runtime_id(vscode_device_id_path().as_deref())
}

/// Load VS Code machine ID from env, system path, or ephemeral UUID (`FR-015`).
///
/// Sent as `vscode-machineid` to the Copilot API; never panics in read-only containers.
pub fn load_vscode_machine_id() -> String {
    if let Some(id) = read_trimmed_non_empty_env("COPILOT_MACHINE_ID") {
        return id;
    }
    load_or_generate_runtime_id(vscode_machine_id_path().as_deref())
}

fn load_or_generate_runtime_id(path: Option<&Path>) -> String {
    let Some(path) = path else {
        return uuid::Uuid::new_v4().to_string();
    };

    match fs::read_to_string(path) {
        Ok(id) => {
            let id = id.trim().to_string();
            if !id.is_empty() {
                return id;
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return uuid::Uuid::new_v4().to_string();
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Err(err) = fs::write(path, &id) {
        tracing::debug!(
            path = %path.display(),
            error = %err,
            "Using ephemeral runtime identifier (filesystem not writable)"
        );
    }
    id
}

fn vscode_machine_id_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        optional_home_dir()
            .map(|h| h.join("Library/Application Support/Microsoft/DeveloperTools/machineid"))
    } else {
        optional_cache_dir().map(|c| c.join("Microsoft/DeveloperTools/machineid"))
    }
}

fn vscode_device_id_path() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        optional_home_dir()
            .map(|h| h.join("Library/Application Support/Microsoft/DeveloperTools/deviceid"))
    } else {
        optional_cache_dir().map(|c| c.join("Microsoft/DeveloperTools/deviceid"))
    }
}

// ============================================================================
// Sandboxed Local Storage Identifiers (`FR-006`)
// ============================================================================

/// Validated storage identifier strictly confined to safe file stems (`FR-006`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeStorageIdentifier(String);

impl SafeStorageIdentifier {
    /// Validate a thread or session identifier:
    /// - Length `1..=128` bytes
    /// - Every byte satisfies `b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')`
    /// - Must NOT equal `.` or `..`, and must NOT contain `..` path segments, `'/'`, `'\\'`, or `'\0'`
    pub fn parse(raw: &str) -> Result<Self, Error> {
        let bytes = raw.as_bytes();
        if bytes.is_empty() || bytes.len() > 128 {
            return Err(Error::InvalidRequest(
                "Invalid identifier: length must be between 1 and 128 characters".into(),
            ));
        }
        if raw == "." || raw == ".." || raw.contains("..") {
            return Err(Error::InvalidRequest(
                "Invalid identifier: path traversal sequences are not permitted".into(),
            ));
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(Error::InvalidRequest(
                "Invalid identifier: only ASCII alphanumeric, '-', '_', and '.' characters are permitted".into(),
            ));
        }
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Resolve `<base_dir>/<id>.json` after verifying `SafeStorageIdentifier`,
/// confirming `path.parent() == Some(base_dir)`, and rejecting symlinks (`FR-006`).
pub fn resolve_confined_json_path(base_dir: &Path, raw_id: &str) -> Result<PathBuf, Error> {
    let safe_id = SafeStorageIdentifier::parse(raw_id)?;
    let path = base_dir.join(format!("{}.json", safe_id.as_str()));
    if path.parent() != Some(base_dir) {
        return Err(Error::InvalidRequest(
            "Invalid identifier: escaped storage directory".into(),
        ));
    }

    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(Error::InvalidRequest(
                "Refusing to access symbolic link inside local storage directory".into(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::Io(e)),
    }

    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_storage_identifier_accepts_normal_ids_and_rejects_traversal() {
        assert!(SafeStorageIdentifier::parse("T-019d90e9-abc_123.v1").is_ok());
        assert!(SafeStorageIdentifier::parse("").is_err());
        assert!(SafeStorageIdentifier::parse(".").is_err());
        assert!(SafeStorageIdentifier::parse("..").is_err());
        assert!(SafeStorageIdentifier::parse("../secrets").is_err());
        assert!(SafeStorageIdentifier::parse("..\\secrets").is_err());
        assert!(SafeStorageIdentifier::parse("foo/bar").is_err());
        assert!(SafeStorageIdentifier::parse("foo..bar").is_err());
        assert!(SafeStorageIdentifier::parse("foo%2fbar").is_err());
        assert!(SafeStorageIdentifier::parse(&"a".repeat(129)).is_err());
    }

    #[test]
    fn resolve_confined_json_path_blocks_symlinks() {
        let dir = std::env::temp_dir().join(format!("copilot-proxy-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let outside = std::env::temp_dir().join(format!("outside-{}.json", uuid::Uuid::new_v4()));
        fs::write(&outside, b"{}").unwrap();

        let link_path = dir.join("evil-link.json");
        std::os::unix::fs::symlink(&outside, &link_path).unwrap();

        let res = resolve_confined_json_path(&dir, "evil-link");
        assert!(res.is_err());

        let _ = fs::remove_file(&link_path);
        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_token_sets_0600_and_0700_atomically() {
        let root =
            std::env::temp_dir().join(format!("copilot-token-test-{}", uuid::Uuid::new_v4()));
        let nested_dir = root.join("sub");
        let token_file = nested_dir.join("github_token");

        write_token(&token_file, "ghu_test_secret").unwrap();

        let dir_mode = fs::metadata(&nested_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&token_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
        assert_eq!(fs::read_to_string(&token_file).unwrap(), "ghu_test_secret");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn credential_precedence_prefers_saved_and_copilot_vars_over_ambient_github_token() {
        let dir = std::env::temp_dir().join(format!("copilot-cred-prec-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let secret_file = dir.join("k8s_secret_token");
        let saved_file = dir.join("saved_device_token");
        fs::write(&secret_file, "ghu_from_secret_file\n").unwrap();
        fs::write(&saved_file, "ghu_from_saved_file\n").unwrap();

        // 1. COPILOT_GITHUB_TOKEN wins over everything
        let c1 = resolve_github_credential_with(
            Some("ghu_from_env".into()),
            Some(secret_file.to_str().unwrap()),
            Some(&saved_file),
            Some("ghp_ambient_pat".into()),
        )
        .unwrap();
        assert_eq!(c1.token, "ghu_from_env");
        assert_eq!(c1.source, CredentialSourceKind::CopilotEnv);

        // 2. COPILOT_GITHUB_TOKEN_FILE wins over saved file and ambient GITHUB_TOKEN
        let c2 = resolve_github_credential_with(
            None,
            Some(secret_file.to_str().unwrap()),
            Some(&saved_file),
            Some("ghp_ambient_pat".into()),
        )
        .unwrap();
        assert_eq!(c2.token, "ghu_from_secret_file");
        assert_eq!(c2.source, CredentialSourceKind::CopilotSecretFile);

        // 3. Saved device file wins over ambient GITHUB_TOKEN (`SC-006`)
        let c3 = resolve_github_credential_with(
            None,
            None,
            Some(&saved_file),
            Some("ghp_ambient_pat".into()),
        )
        .unwrap();
        assert_eq!(c3.token, "ghu_from_saved_file");
        assert_eq!(c3.source, CredentialSourceKind::SavedDeviceFile);

        // 4. Ambient GITHUB_TOKEN used only when no Copilot-specific source exists
        let missing_saved = dir.join("nonexistent");
        let c4 = resolve_github_credential_with(
            None,
            None,
            Some(&missing_saved),
            Some("ghu_ambient_fallback".into()),
        )
        .unwrap();
        assert_eq!(c4.token, "ghu_ambient_fallback");
        assert_eq!(c4.source, CredentialSourceKind::AmbientGithubEnv);

        // Redacted Debug never leaks token string
        let dbg = format!("{c1:?}");
        assert!(!dbg.contains("ghu_from_env"));
        assert!(dbg.contains("[REDACTED]"));

        let _ = fs::remove_dir_all(&dir);
    }
}
