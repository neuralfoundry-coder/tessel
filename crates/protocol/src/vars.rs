//! Environment variables that every new shell gets. They often hold tokens, so the file
//! is encrypted for the current Windows user and never becomes part of a session's saved
//! state. The UI writes it and the host reads it when it starts a shell.

use crate::win;
use anyhow::{Context, Result, bail};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Next to the config file.
fn file() -> Result<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let dir = match set("TESSEL_CONFIG") {
        Some(config) => PathBuf::from(config)
            .parent()
            .context("TESSEL_CONFIG has no folder")?
            .to_path_buf(),
        None => PathBuf::from(set("APPDATA").context("APPDATA is not set")?).join("tessel"),
    };
    Ok(dir.join("environment.dat"))
}

/// Letters, digits and `_`, so that a name works in every shell.
pub fn is_valid_name(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn load() -> Result<Vec<(String, String)>> {
    load_from(&file()?)
}

pub fn load_from(path: &Path) -> Result<Vec<(String, String)>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).context("could not read the environment variables"),
    };
    let plain = win::unprotect(&bytes).context("could not decrypt the environment variables")?;
    postcard::from_bytes(&plain).context("the environment variables are damaged")
}

pub fn save(vars: &[(String, String)]) -> Result<()> {
    save_to(&file()?, vars)
}

pub fn save_to(path: &Path, vars: &[(String, String)]) -> Result<()> {
    if vars
        .iter()
        .any(|(name, value)| !is_valid_name(name) || value.contains('\0'))
    {
        bail!("invalid environment variable");
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = win::protect(&postcard::to_allocvec(vars)?)?;
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for good in ["GH_TOKEN", "_x", "a1"] {
            assert!(is_valid_name(good), "{good}");
        }
        for bad in ["", "1a", "A B", "A=B", "A:B", "이름"] {
            assert!(!is_valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn encryption_round_trips_and_hides_the_text() {
        let secret = b"token-in-plain-text";
        let sealed = win::protect(secret).unwrap();
        assert!(!sealed.windows(secret.len()).any(|w| w == secret));
        assert_eq!(win::unprotect(&sealed).unwrap(), secret);
        assert!(win::unprotect(&sealed[..sealed.len() - 4]).is_err());
    }
}
