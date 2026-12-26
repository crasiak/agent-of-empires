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

/// Bound to the published fork and upstream v1.30 histories. Version compatibility
/// must be checked first; later upstream releases need a fresh collision review.
pub(super) fn admit(app: &Path, cursor: u32, runner_held: bool) -> Result<()> {
    let app = AnchoredDir::open(app)?;
    if marked(&app)? || cursor >= 83 {
        return Ok(());
    }
    let no_cursor = app.entry_stat(Path::new(".schema_version"))?.is_none();
    let empty = app
        .read_dir_complete(Path::new(""), 2)?
        .iter()
        .all(|name| runner_held && name == ".migration-runner.lock");
    ensure!(
        cursor == 0 && no_cursor && empty,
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
    fn only_a_truly_empty_unversioned_app_is_fresh() {
        let app = tempfile::tempdir().unwrap();
        admit(app.path(), 0, false).unwrap();
        fs::write(app.path().join(".schema_version"), b"0").unwrap();
        assert!(admit(app.path(), 0, false).is_err());
        fs::remove_file(app.path().join(".schema_version")).unwrap();
        fs::write(app.path().join("retained"), b"original bytes").unwrap();
        assert!(admit(app.path(), 0, false).is_err());
        assert_eq!(
            fs::read(app.path().join("retained")).unwrap(),
            b"original bytes"
        );
    }

    #[test]
    fn admission_requires_published_range_or_explicit_safe_lineage() {
        for cursor in [0, 40, 72, 79, 81, 82, 83, 86, 87, 95, 96] {
            let app = tempfile::tempdir().unwrap();
            fs::write(app.path().join(".schema_version"), cursor.to_string()).unwrap();
            assert_eq!(admit(app.path(), cursor, false).is_ok(), cursor >= 83);
            publish(app.path()).unwrap();
            admit(app.path(), cursor, false).unwrap();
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
            assert!(admit(app.path(), 86, false).is_err());
            assert_eq!(fs::read_to_string(app.path().join(MARKER)).unwrap(), body);
        }
        let app = tempfile::tempdir().unwrap();
        let other = tempfile::NamedTempFile::new().unwrap();
        fs::write(other.path(), CONTENT).unwrap();
        symlink(other.path(), app.path().join(MARKER)).unwrap();
        assert!(admit(app.path(), 86, false).is_err());
        assert_eq!(fs::read(other.path()).unwrap(), CONTENT);
    }
}
