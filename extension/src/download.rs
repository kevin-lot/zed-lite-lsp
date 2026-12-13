//! The server of the last GitHub release, in the working folder of the extension.

use std::fs;
use std::path::Path;

use zed_extension_api::{
    self as zed, Architecture, DownloadedFileType, GithubReleaseOptions, LanguageServerId,
    LanguageServerInstallationStatus as Status, Os, Result,
};

use crate::BINARY;

/// A download that stops leaves this file: the name of a version is always a full file.
const PARTIAL: &str = "download.part";
const REPOSITORY: &str = "kevin-lot/zed-lite-lsp";
/// Zed gives this folder to the extension.
const WORK_DIR: &str = ".";

/// Downloads the server of the last release, when the folder does not have it. Without the
/// network, a version of an earlier download is used.
pub(crate) fn server(id: &LanguageServerId) -> Result<String> {
    let (os, architecture) = zed::current_platform();
    let asset_name = match asset_name(os, architecture) {
        Err(error) => return Err(error),
        Ok(asset_name) => asset_name,
    };
    match update(id, &asset_name) {
        Err(error) => return installed(Path::new(WORK_DIR)).pop().ok_or(error),
        Ok(file_name) => return Ok(file_name),
    }
}

/// The file of the release for a computer, as `mise-tasks/local/package` names it.
fn asset_name(os: Os, architecture: Architecture) -> Result<String> {
    match (os, architecture) {
        (Os::Linux, Architecture::X8664) => {
            return Ok(format!("{BINARY}-x86_64-unknown-linux-gnu.gz"));
        }
        (Os::Linux | Os::Mac | Os::Windows, _) => {
            return Err(format!(
                "no release of {BINARY} for this computer: run `cargo install --locked --path crates/server`"
            ));
        }
    }
}

/// Downloads a version, then removes the other ones.
fn install(url: &str, file_name: &str) -> Result<()> {
    let downloaded = zed::download_file(url, PARTIAL, DownloadedFileType::Gzip)
        .and_then(|()| return zed::make_file_executable(PARTIAL))
        .and_then(|()| {
            return fs::rename(PARTIAL, file_name).map_err(|error| return error.to_string());
        });
    match downloaded {
        Err(error) => return Err(error),
        Ok(()) => {}
    }
    for old in installed(Path::new(WORK_DIR)) {
        if old != file_name {
            // An old version that stays does no harm: the next download removes it.
            fs::remove_file(old).unwrap_or_default();
        }
    }
    return Ok(());
}

/// The file names of the downloaded versions, the last download at the end.
fn installed(dir: &Path) -> Vec<String> {
    let prefix = format!("{BINARY}-");
    let entries = match fs::read_dir(dir) {
        Err(_) => return Vec::new(),
        Ok(entries) => entries,
    };
    let mut files: Vec<_> = entries
        .filter_map(|entry| return entry.ok())
        .filter_map(|entry| {
            let modified = entry
                .metadata()
                .and_then(|metadata| return metadata.modified())
                .ok();
            return entry
                .file_name()
                .into_string()
                .ok()
                .map(|name| return (modified, name));
        })
        .filter(|(_, name)| return name.starts_with(&prefix))
        .collect();
    files.sort();
    return files.into_iter().map(|(_, name)| return name).collect();
}

/// The file name of the last version, after its download if it is new.
fn update(id: &LanguageServerId, asset_name: &str) -> Result<String> {
    zed::set_language_server_installation_status(id, &Status::CheckingForUpdate);
    let options = GithubReleaseOptions {
        pre_release: false,
        require_assets: true,
    };
    let release = match zed::latest_github_release(REPOSITORY, options) {
        Err(error) => return Err(error),
        Ok(release) => release,
    };
    let file_name = format!("{BINARY}-{}", release.version);
    if Path::new(&file_name).is_file() {
        return Ok(file_name);
    }
    let asset = release
        .assets
        .iter()
        .find(|asset| return asset.name == asset_name);
    let url = match asset {
        None => {
            return Err(format!(
                "the release {} has no {asset_name}",
                release.version
            ));
        }
        Some(asset) => &asset.download_url,
    };
    zed::set_language_server_installation_status(id, &Status::Downloading);
    return install(url, &file_name).map(|()| return file_name);
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;

    #[test]
    fn asset_name_for_linux() {
        assert_eq!(
            asset_name(Os::Linux, Architecture::X8664),
            Ok("zed-lite-lsp-x86_64-unknown-linux-gnu.gz".to_owned())
        );
    }

    #[test]
    fn asset_name_without_release() {
        let error = asset_name(Os::Mac, Architecture::Aarch64).unwrap_err();
        assert!(error.contains("cargo install"), "{error}");
    }

    #[test]
    fn installed_ends_with_the_last_download() {
        let dir = tempfile::tempdir().unwrap();
        // As text, v0.9.0 comes after v0.10.0.
        for (name, seconds) in [("zed-lite-lsp-v0.10.0", 2), ("zed-lite-lsp-v0.9.0", 1)] {
            let file = fs::File::create(dir.path().join(name)).unwrap();
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
                .unwrap();
        }
        assert_eq!(
            installed(dir.path()),
            ["zed-lite-lsp-v0.9.0", "zed-lite-lsp-v0.10.0"]
        );
    }

    #[test]
    fn installed_ignores_the_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        for name in [PARTIAL, "zed-lite-lsp-v0.2.0"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        assert_eq!(installed(dir.path()), ["zed-lite-lsp-v0.2.0"]);
    }

    #[test]
    fn installed_without_folder() {
        assert_eq!(
            installed(Path::new("/no/such/folder")),
            Vec::<String>::new()
        );
    }
}
