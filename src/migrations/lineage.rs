use crate::session::AnchoredDir;
use anyhow::{ensure, Context, Result};
use std::io::Read;
use std::path::Path;

const MARKER: &str = ".schema_lineage";
const FORK: &str = "crasiak-fork";
const CONTENT: &[u8] = b"lineage = \"crasiak-fork\"\n";

fn marked(app: &AnchoredDir) -> Result<bool> {
    let path = Path::new(MARKER);
    let Some(stat) = app.entry_stat(path)? else {
        return Ok(false);
    };
    ensure!(
        stat.st_mode & libc::S_IFMT == libc::S_IFREG
            && stat.st_uid == unsafe { libc::geteuid() }
            && stat.st_nlink == 1
            && (0..=256).contains(&stat.st_size),
        "unsafe schema lineage marker; nothing was changed"
    );
    let file = app
        .open_regular(path, 256)?
        .context("schema lineage marker disappeared; nothing was changed")?;
    let mut bytes = Vec::new();
    file.take(257).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 256,
        "schema lineage marker is too large; nothing was changed"
    );
    let marker: toml::Table = std::str::from_utf8(&bytes)?
        .parse()
        .context("invalid schema lineage marker; nothing was changed")?;
    ensure!(
        marker.get("lineage").and_then(toml::Value::as_str) == Some(FORK),
        "unsupported schema lineage; nothing was changed"
    );
    Ok(true)
}

/// The first fork migration (v042_afk_control) creates this private directory, and no
/// upstream release creates it, so fork main stores at cursors 42 through 91 carry it even
/// when no lineage marker was ever written.
const FORK_AFK_ROOT: &str = "afk";
const FORK_AFK_INTRODUCED: u32 = 42;

/// The highest cursor any published upstream release writes (v1.32.0, upstream v091).
const UPSTREAM_MAX_CURSOR: u32 = 91;

fn fork_afk_root(app: &AnchoredDir) -> Result<bool> {
    let Some(stat) = app.entry_stat(Path::new(FORK_AFK_ROOT))? else {
        return Ok(false);
    };
    Ok(stat.st_mode & libc::S_IFMT == libc::S_IFDIR
        && stat.st_uid == unsafe { libc::geteuid() }
        && stat.st_mode & 0o077 == 0)
}

/// Bound to the published fork and upstream v1.32 histories. Version compatibility
/// must be checked first; later upstream releases need a fresh collision review.
///
/// Upstream v1.32 writes cursors up to 91, so an unmarked cursor from 83 through 91 may
/// be an upstream store (v1.30 only reached 82). Fork installs that stopped at 86 before
/// lineage markers existed still carry the private `afk` root, so they stay admitted.
///
/// Admitted without a marker:
/// - cursors above [`UPSTREAM_MAX_CURSOR`], which only the fork wrote;
/// - no `.schema_version` at all, even when Home Manager or Ledger seeded config first,
///   because no release has run there yet (fork main migrated such a dir from 0);
/// - cursors 42 through [`UPSTREAM_MAX_CURSOR`] holding the fork's private `afk` root,
///   which every fork main install at those cursors carries, finished or not.
pub(super) fn admit(app: &Path, cursor: u32) -> Result<()> {
    let app = AnchoredDir::open(app)?;
    if marked(&app)? || cursor > UPSTREAM_MAX_CURSOR {
        return Ok(());
    }
    let no_cursor = app.entry_stat(Path::new(".schema_version"))?.is_none();
    if cursor == 0 && no_cursor {
        return Ok(());
    }
    ensure!(
        cursor >= FORK_AFK_INTRODUCED && fork_afk_root(&app)?,
        "data schema cursor {cursor}: the history cannot be identified as the maintained fork; \
         nothing was changed. Raw upstream imports are unsupported. Preserve the directory and \
         use the maintained-fork recovery workflow with verified history; do not lower the cursor \
         or create a lineage marker by guessing"
    );
    Ok(())
}

/// Record proven history under the runner lock, before transformations. The cursor,
/// not this marker, records completion and lets interrupted upgrades resume.
pub(super) fn publish(app: &Path) -> Result<()> {
    let app = AnchoredDir::open(app)?;
    if !marked(&app)? {
        app.bind_file(std::ffi::OsStr::new(MARKER))?
            .replace(CONTENT)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn an_unversioned_app_is_fresh_even_with_seeded_config() {
        let app = tempfile::tempdir().unwrap();
        admit(app.path(), 0).unwrap();
        fs::write(app.path().join("config.toml"), b"[session]\n").unwrap();
        fs::create_dir_all(app.path().join("profiles/personal")).unwrap();
        fs::write(app.path().join("profiles/personal/config.toml"), b"").unwrap();
        admit(app.path(), 0).unwrap();
        fs::write(app.path().join(".schema_version"), b"0").unwrap();
        assert!(admit(app.path(), 0).is_err());
        assert_eq!(
            fs::read(app.path().join("config.toml")).unwrap(),
            b"[session]\n"
        );
    }

    #[test]
    fn a_partial_fork_main_run_is_identified_by_its_private_afk_root() {
        use std::os::unix::fs::PermissionsExt;
        for cursor in [41, 42, 61, 72, 82, 83, 86, 91] {
            let app = tempfile::tempdir().unwrap();
            fs::write(app.path().join(".schema_version"), cursor.to_string()).unwrap();
            let root = app.path().join(FORK_AFK_ROOT);
            fs::create_dir(&root).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(
                admit(app.path(), cursor).is_err(),
                "shared root, cursor {cursor}"
            );
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                admit(app.path(), cursor).is_ok(),
                cursor >= 42,
                "cursor {cursor}"
            );
        }
        let app = tempfile::tempdir().unwrap();
        fs::write(app.path().join(".schema_version"), b"61").unwrap();
        fs::write(app.path().join(FORK_AFK_ROOT), b"not a directory").unwrap();
        assert!(admit(app.path(), 61).is_err());
    }

    #[test]
    fn admission_requires_published_range_or_explicit_safe_lineage() {
        for cursor in [0, 40, 72, 79, 81, 82, 83, 86, 87, 91, 92, 96, 105] {
            let app = tempfile::tempdir().unwrap();
            fs::write(app.path().join(".schema_version"), cursor.to_string()).unwrap();
            assert_eq!(
                admit(app.path(), cursor).is_ok(),
                cursor > UPSTREAM_MAX_CURSOR,
                "cursor {cursor}"
            );
            publish(app.path()).unwrap();
            admit(app.path(), cursor).unwrap();
            let before = fs::read(app.path().join(MARKER)).unwrap();
            publish(app.path()).unwrap();
            assert_eq!(fs::read(app.path().join(MARKER)).unwrap(), before);
        }
        for body in [
            "not = [toml",
            "lineage = 'upstream'",
            "other = 'crasiak-fork'",
        ] {
            let app = tempfile::tempdir().unwrap();
            fs::write(app.path().join(MARKER), body).unwrap();
            assert!(admit(app.path(), 86).is_err());
            assert_eq!(fs::read_to_string(app.path().join(MARKER)).unwrap(), body);
        }
        let app = tempfile::tempdir().unwrap();
        let other = tempfile::NamedTempFile::new().unwrap();
        fs::write(other.path(), CONTENT).unwrap();
        symlink(other.path(), app.path().join(MARKER)).unwrap();
        assert!(admit(app.path(), 86).is_err());
        assert_eq!(fs::read(other.path()).unwrap(), CONTENT);
    }
}
