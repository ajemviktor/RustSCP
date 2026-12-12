use crate::models::Site;
use directories::ProjectDirs;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn config_path() -> Option<PathBuf> {
    ProjectDirs::from("", "", "rustscp").map(|d| d.config_dir().join("sites.json"))
}

pub fn load_sites() -> Vec<Site> {
    let Some(path) = config_path() else {
        return Vec::new();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_sites(sites: &[Site]) -> anyhow::Result<()> {
    let Some(path) = config_path() else {
        anyhow::bail!("Cannot resolve config directory");
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string(sites)?;
    fs::write(&path, json)?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}
