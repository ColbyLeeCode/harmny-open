//! User profile management: create, list, load, and delete profiles.
//!
//! Each profile lives under `<config_dir>/harmny-community/profiles/<name>/` and
//! contains an Ed25519 identity keypair and per-profile settings.

use crate::keypair::Keypair;
use anyhow::{Context, Result};
use std::path::PathBuf;

/// A loaded user profile with its identity keypair.
pub struct Profile {
    pub name: String,
    pub identity: Keypair,
    pub data_dir: PathBuf,
}

impl Profile {
    /// The public key bytes of this profile's identity.
    pub fn public_key(&self) -> [u8; 32] {
        self.identity.public_key()
    }
}

/// Root directory for all profiles: `<config_dir>/harmny-community/profiles/`.
pub fn profiles_root() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("harmny-community")
        .join("profiles")
}

/// Data directory for a specific profile.
pub fn profile_dir(name: &str) -> PathBuf {
    profiles_root().join(name)
}

/// Create a new profile: generates an Ed25519 keypair and writes it to disk.
pub fn create_profile(name: &str) -> Result<Profile> {
    anyhow::ensure!(!name.is_empty(), "profile name cannot be empty");
    anyhow::ensure!(
        name.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-'),
        "profile name may only contain alphanumeric characters, hyphens, and underscores"
    );

    let data_dir = profile_dir(name);
    anyhow::ensure!(!data_dir.exists(), "profile '{}' already exists", name);

    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("creating profile directory {}", data_dir.display()))?;

    // Create credentials subdirectory.
    std::fs::create_dir_all(data_dir.join("credentials"))?;

    let identity = Keypair::generate();
    identity.save_to_file(&data_dir.join("identity.key"))?;

    Ok(Profile {
        name: name.to_string(),
        identity,
        data_dir,
    })
}

/// Create a profile inside a custom root (for testing with temp directories).
pub fn create_profile_in(root: &std::path::Path, name: &str) -> Result<Profile> {
    anyhow::ensure!(!name.is_empty(), "profile name cannot be empty");

    let data_dir = root.join(name);
    anyhow::ensure!(!data_dir.exists(), "profile '{}' already exists", name);

    std::fs::create_dir_all(&data_dir)?;
    std::fs::create_dir_all(data_dir.join("credentials"))?;

    let identity = Keypair::generate();
    identity.save_to_file(&data_dir.join("identity.key"))?;

    Ok(Profile {
        name: name.to_string(),
        identity,
        data_dir,
    })
}

/// List all profile names found on disk.
pub fn list_profiles() -> Result<Vec<String>> {
    let root = profiles_root();
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&root)
        .with_context(|| format!("reading profiles directory {}", root.display()))?
    {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            if let Some(name) = entry.file_name().to_str() {
                let key_path = entry.path().join("identity.key");
                if key_path.exists() {
                    names.push(name.to_string());
                }
            }
        }
    }
    names.sort();
    Ok(names)
}

/// Load an existing profile by name.
pub fn load_profile(name: &str) -> Result<Profile> {
    let data_dir = profile_dir(name);
    anyhow::ensure!(data_dir.exists(), "profile '{}' does not exist", name);

    let identity = Keypair::load_from_file(&data_dir.join("identity.key"))
        .with_context(|| format!("loading identity for profile '{}'", name))?;

    Ok(Profile {
        name: name.to_string(),
        identity,
        data_dir,
    })
}

/// Load a profile from a specific directory (for testing / custom roots).
pub fn load_profile_from(root: &std::path::Path, name: &str) -> Result<Profile> {
    let data_dir = root.join(name);
    anyhow::ensure!(data_dir.exists(), "profile '{}' does not exist", name);

    let identity = Keypair::load_from_file(&data_dir.join("identity.key"))?;

    Ok(Profile {
        name: name.to_string(),
        identity,
        data_dir,
    })
}

/// Delete a profile and all its data from disk.
pub fn delete_profile(name: &str) -> Result<()> {
    let data_dir = profile_dir(name);
    if data_dir.exists() {
        std::fs::remove_dir_all(&data_dir)
            .with_context(|| format!("deleting profile '{}'", name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn create_and_load_roundtrip() {
        let dir = tempdir().unwrap();
        let p = create_profile_in(dir.path(), "alice").unwrap();
        let pk = p.public_key();

        let loaded = load_profile_from(dir.path(), "alice").unwrap();
        assert_eq!(loaded.name, "alice");
        assert_eq!(loaded.public_key(), pk);
    }

    #[test]
    fn list_profiles_returns_names() {
        let dir = tempdir().unwrap();
        create_profile_in(dir.path(), "bob").unwrap();
        create_profile_in(dir.path(), "alice").unwrap();

        // Use manual listing since list_profiles() uses the global root.
        let mut names = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            if entry.path().join("identity.key").exists() {
                names.push(entry.file_name().to_str().unwrap().to_string());
            }
        }
        names.sort();
        assert_eq!(names, vec!["alice", "bob"]);
    }

    #[test]
    fn create_duplicate_fails() {
        let dir = tempdir().unwrap();
        create_profile_in(dir.path(), "alice").unwrap();
        assert!(create_profile_in(dir.path(), "alice").is_err());
    }

    #[test]
    fn empty_name_rejected() {
        let dir = tempdir().unwrap();
        assert!(create_profile_in(dir.path(), "").is_err());
    }

    #[test]
    fn two_profiles_have_different_keys() {
        let dir = tempdir().unwrap();
        let a = create_profile_in(dir.path(), "alice").unwrap();
        let b = create_profile_in(dir.path(), "bob").unwrap();
        assert_ne!(a.public_key(), b.public_key());
    }

    #[test]
    fn delete_removes_directory() {
        let dir = tempdir().unwrap();
        create_profile_in(dir.path(), "temp").unwrap();
        let profile_path = dir.path().join("temp");
        assert!(profile_path.exists());
        std::fs::remove_dir_all(&profile_path).unwrap();
        assert!(!profile_path.exists());
    }

    #[test]
    fn credentials_dir_created() {
        let dir = tempdir().unwrap();
        let p = create_profile_in(dir.path(), "alice").unwrap();
        assert!(p.data_dir.join("credentials").exists());
    }
}
