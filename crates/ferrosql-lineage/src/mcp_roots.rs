use std::path::PathBuf;
use std::time::Duration;

use rmcp::{Peer, RoleServer};

pub(crate) const ROOTS_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum FolderSource {
    Fixed(PathBuf),
    Auto { fallback: Option<PathBuf> },
    Static,
}

pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    file_uri_to_path_for(uri, cfg!(windows))
}

fn file_uri_to_path_for(uri: &str, is_windows: bool) -> Option<PathBuf> {
    let prefix = uri.get(..7)?;
    if !prefix.eq_ignore_ascii_case("file://") {
        return None;
    }
    let without_qf = uri.get(7..)?.split(['?', '#']).next().unwrap_or_default();
    let slash = without_qf.find('/')?;
    let authority = &without_qf[..slash];
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let decoded = percent_decode(&without_qf[slash..])?;
    let bytes = decoded.as_bytes();
    let path = if is_windows
        && bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn first_valid_root_dir(
    uris: impl IntoIterator<Item = impl AsRef<str>>,
) -> Option<PathBuf> {
    for uri in uris {
        let Some(path) = file_uri_to_path(uri.as_ref()) else {
            continue;
        };
        if let Ok(canon) = std::fs::canonicalize(&path)
            && canon.is_dir()
        {
            return Some(canon);
        }
    }
    None
}

pub(crate) async fn resolve_folder(
    source: &FolderSource,
    peer: Option<&Peer<RoleServer>>,
) -> Result<PathBuf, String> {
    match source {
        FolderSource::Fixed(path) => Ok(path.clone()),
        FolderSource::Static => {
            Err("server was constructed from an in-memory graph without a folder".to_owned())
        }
        FolderSource::Auto { fallback } => {
            if let Some(peer) = peer
                && peer
                    .peer_info()
                    .is_some_and(|info| info.capabilities.roots.is_some())
                && let Some(dir) = query_client_root(peer).await
            {
                return Ok(dir);
            }
            match fallback {
                Some(dir) if dir.is_dir() => Ok(dir.clone()),
                Some(dir) => Err(format!("fallback folder is not a directory: {}", dir.display())),
                None => Err(
                    "no workspace root from MCP roots/list and current working directory is unavailable"
                        .to_owned(),
                ),
            }
        }
    }
}

#[expect(
    deprecated,
    reason = "MCP clients expose workspace roots via roots/list"
)]
async fn query_client_root(peer: &Peer<RoleServer>) -> Option<PathBuf> {
    let result = tokio::time::timeout(ROOTS_TIMEOUT, peer.list_roots()).await;
    let Ok(Ok(listed)) = result else {
        return None;
    };
    first_valid_root_dir(listed.roots.iter().map(|r| r.uri.as_str()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{file_uri_to_path_for, first_valid_root_dir};

    #[test]
    fn parses_unix_and_localhost_file_uris() {
        assert_eq!(
            file_uri_to_path_for("file:///tmp/my%20repo/caf%C3%A9", false),
            Some(PathBuf::from("/tmp/my repo/café"))
        );
        assert_eq!(
            file_uri_to_path_for("file://localhost/tmp/repo", false),
            Some(PathBuf::from("/tmp/repo"))
        );
        assert_eq!(
            file_uri_to_path_for("FILE://LOCALHOST/tmp/repo", false),
            Some(PathBuf::from("/tmp/repo"))
        );
        assert_eq!(
            file_uri_to_path_for("file:///tmp/repo?x=1#top", false),
            Some(PathBuf::from("/tmp/repo"))
        );
    }

    #[test]
    fn parses_windows_drive_file_uris() {
        assert_eq!(
            file_uri_to_path_for("file:///C:/Users/me/repo", true),
            Some(PathBuf::from("C:/Users/me/repo"))
        );
        assert_eq!(
            file_uri_to_path_for("file:///c%3A/Users/me/my%20repo", true),
            Some(PathBuf::from("c:/Users/me/my repo"))
        );
    }

    #[test]
    fn rejects_non_local_and_non_file_uris() {
        assert_eq!(
            file_uri_to_path_for("https://example.com/repo", false),
            None
        );
        assert_eq!(
            file_uri_to_path_for("file://remote-host/share/repo", false),
            None
        );
        assert_eq!(file_uri_to_path_for("file://", false), None);
    }

    #[test]
    fn first_valid_root_dir_skips_missing_and_files() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "ferrosql-mcp-roots-test-{}-{stamp}",
            std::process::id()
        ));
        let good = base.join("good");
        let file = base.join("not_a_dir.sql");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(&file, "SELECT 1").unwrap();

        let good_canon = std::fs::canonicalize(&good).unwrap();
        let missing_uri = format!("file://{}", base.join("missing").display());
        let file_uri = format!("file://{}", file.display());
        let good_uri = format!("file://{}", good.display());

        let found = first_valid_root_dir([
            "https://example.com/ignored",
            missing_uri.as_str(),
            file_uri.as_str(),
            good_uri.as_str(),
        ]);
        let _ = std::fs::remove_dir_all(&base);
        assert_eq!(found, Some(good_canon));
    }
}
