//! Secret loading helpers.
//!
//! Every secret supports a `<NAME>_FILE` companion variable (the value being a
//! path) so production deployments can mount secrets as files instead of
//! exposing them through the process environment. The plain environment
//! variable remains supported for local development.

/// Reads a secret from `<NAME>_FILE` (preferred) or `<NAME>`.
///
/// Returns `None` when neither is configured or the file cannot be read.
pub fn read_secret(name: &str) -> Option<String> {
    let file_var = format!("{name}_FILE");
    if let Ok(path) = std::env::var(&file_var) {
        let path = path.trim();
        if !path.is_empty() {
            return match std::fs::read_to_string(path) {
                Ok(content) => {
                    let value = content.trim_end_matches(['\r', '\n']).to_string();
                    if value.is_empty() {
                        tracing::error!(variable = %file_var, "secret file is empty");
                        None
                    } else {
                        Some(value)
                    }
                }
                Err(e) => {
                    tracing::error!(error = %e, variable = %file_var, "could not read secret file");
                    None
                }
            };
        }
    }
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Copies a file-backed secret into the matching environment variable.
///
/// Only an explicitly configured `<NAME>_FILE` overrides the environment; this
/// is called before the configuration template runs.
pub fn export_file_secret_to_env(name: &str) {
    let file_var = format!("{name}_FILE");
    let Ok(path) = std::env::var(&file_var) else {
        return;
    };
    let path = path.trim();
    if path.is_empty() {
        return;
    }
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let value = content.trim_end_matches(['\r', '\n']).to_string();
            if value.is_empty() {
                tracing::error!(variable = %file_var, "secret file is empty");
            } else {
                std::env::set_var(name, value);
            }
        }
        Err(e) => tracing::error!(error = %e, variable = %file_var, "could not read secret file"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_secret_returns_none() {
        assert!(read_secret("RFORM_TEST_SECRET_DOES_NOT_EXIST").is_none());
    }

    #[test]
    fn file_secret_takes_precedence_and_trims_newlines() {
        let path = std::env::temp_dir().join(format!(
            "rform-secret-test-{}",
            crate::services::auth::random_hex(8)
        ));
        std::fs::write(&path, "from-file\n").unwrap();
        std::env::set_var("RFORM_TEST_SECRET", "from-env");
        std::env::set_var("RFORM_TEST_SECRET_FILE", &path);
        assert_eq!(
            read_secret("RFORM_TEST_SECRET").as_deref(),
            Some("from-file")
        );
        std::env::remove_var("RFORM_TEST_SECRET");
        std::env::remove_var("RFORM_TEST_SECRET_FILE");
        let _ = std::fs::remove_file(path);
    }
}
