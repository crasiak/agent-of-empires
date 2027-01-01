//! Shared config.toml enumeration and rewriting for migrations.

use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, warn};

/// The global `config.toml` plus every `profiles/*/config.toml`.
pub(super) fn all_configs(app_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = vec![app_dir.join("config.toml")];
    paths.extend(profile_configs(app_dir)?);
    Ok(paths)
}

/// Every `profiles/*/config.toml`.
pub(super) fn profile_configs(app_dir: &Path) -> Result<Vec<PathBuf>> {
    let profiles = app_dir.join("profiles");
    if !profiles.exists() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    for entry in fs::read_dir(&profiles)? {
        let path = entry?.path();
        if path.is_dir() {
            paths.push(path.join("config.toml"));
        }
    }
    Ok(paths)
}

/// Hand the parsed contents of `path` to `edit`, writing them back only when
/// it reports a change. A missing file is skipped, and so is one that does not
/// parse: a migration correcting a value must not abort boot over a config the
/// user can still fix by hand. A link to a file aoe may not write, such as a
/// Home Manager link into the Nix store, is left as it is with a warning: see
/// [`read_only_link`].
pub(super) fn rewrite(path: &Path, edit: impl FnOnce(&mut toml::Table) -> bool) -> Result<()> {
    rewrite_inner(path, edit, None)
}

/// [`rewrite`] for a migration that carries a user's value forward, where a
/// parse error propagates instead: the schema bump would otherwise drop that
/// value for good, since the legacy key is never read again.
pub(super) fn rewrite_strict(
    path: &Path,
    migration: &str,
    edit: impl FnOnce(&mut toml::Table) -> bool,
) -> Result<()> {
    rewrite_inner(path, edit, Some(migration))
}

/// `strict` names the migration whose parse error propagates; `None` skips.
fn rewrite_inner(
    path: &Path,
    edit: impl FnOnce(&mut toml::Table) -> bool,
    strict: Option<&str>,
) -> Result<()> {
    if !path.exists() {
        debug!("config {} does not exist, skipping", path.display());
        return Ok(());
    }
    let content = fs::read_to_string(path)?;
    let mut doc: toml::Table = match (content.parse(), strict) {
        (Ok(table), _) => table,
        (Err(e), Some(migration)) => {
            return Err(e).with_context(|| {
                format!(
                    "Failed to parse {} during {migration} migration",
                    path.display()
                )
            });
        }
        (Err(e), None) => {
            debug!("failed to parse {}: {e}, skipping", path.display());
            return Ok(());
        }
    };
    let before = doc.clone();
    if !edit(&mut doc) {
        return Ok(());
    }
    if read_only_link(path) {
        let mut keys = Vec::new();
        changed_keys(&before, &doc, "", &mut keys);
        warn!(
            target: "migrations.config_file",
            path = %path.display(),
            keys = %keys.join(", "),
            "left a read-only linked config unchanged; its owner must make these key changes"
        );
        return Ok(());
    }
    crate::session::atomic_write(path, toml::to_string_pretty(&doc)?.as_bytes())?;
    Ok(())
}

/// Whether `path` is a symlink to a file aoe may not replace: the file has no
/// write permission, or aoe cannot create a file beside it. Home Manager and
/// other dotfile managers link configs into read-only stores such as
/// `/nix/store`, and the owner changes them in their own source, so a
/// migration leaves them alone rather than fail the upgrade. A regular file, or
/// a link into a place aoe can write, is not read-only here.
pub(super) fn read_only_link(path: &Path) -> bool {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return false;
    }
    let Ok(target) = crate::session::resolve_symlink_chain(path) else {
        return false;
    };
    if fs::metadata(&target).is_ok_and(|meta| meta.permissions().readonly()) {
        return true;
    }
    target.parent().is_some_and(|dir| !dir_writable(dir))
}

#[cfg(unix)]
fn dir_writable(dir: &Path) -> bool {
    nix::unistd::access(dir, nix::unistd::AccessFlags::W_OK).is_ok()
}

#[cfg(not(unix))]
fn dir_writable(dir: &Path) -> bool {
    fs::metadata(dir).is_ok_and(|meta| !meta.permissions().readonly())
}

/// The dotted keys `edit` removed (`-`), added (`+`) or changed (`~`), without
/// their values, which can hold a command with a secret in it.
fn changed_keys(before: &toml::Table, after: &toml::Table, prefix: &str, out: &mut Vec<String>) {
    for (key, old) in before {
        let name = format!("{prefix}{key}");
        match (old, after.get(key)) {
            (_, None) => out.push(format!("-{name}")),
            (toml::Value::Table(old), Some(toml::Value::Table(new))) => {
                changed_keys(old, new, &format!("{name}."), out)
            }
            (old, Some(new)) if old != new => out.push(format!("~{name}")),
            _ => {}
        }
    }
    for key in after.keys().filter(|key| !before.contains_key(*key)) {
        out.push(format!("+{prefix}{key}"));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Most callers move a value and have no record of a skipped file, so skipping would lose it.
    #[test]
    fn a_file_that_is_not_utf8_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, b"# \xff\n[session]\n").unwrap();
        assert!(rewrite(&path, |_| true).is_err());
    }

    /// A Home Manager profile config as it sits on disk: a link into a read-only store.
    #[cfg(unix)]
    pub(crate) fn read_only_linked(dir: &Path, link: &Path, content: &str) {
        use std::os::unix::fs::PermissionsExt;
        let store = dir.join("store");
        fs::create_dir_all(&store).unwrap();
        let target = store.join(format!("{}", link.display()).replace('/', "_"));
        fs::write(&target, content).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, link).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_linked_config_is_left_unchanged_and_the_rewrite_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("config.toml");
        let content = "[session]\nagent_status_hooks = false\n";
        read_only_linked(dir.path(), &link, content);
        for strict in [false, true] {
            let edit = |doc: &mut toml::Table| {
                doc.insert("touched".into(), true.into());
                true
            };
            if strict {
                rewrite_strict(&link, "test", edit).unwrap();
            } else {
                rewrite(&link, edit).unwrap();
            }
            assert_eq!(fs::read_to_string(&link).unwrap(), content);
            assert!(fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink());
        }
    }

    /// Only a link is left alone: a plain read-only file in a writable directory is replaced as before,
    /// and a link into a writable place is written through.
    #[cfg(unix)]
    #[test]
    fn a_plain_file_or_a_writable_link_is_still_rewritten() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain.toml");
        fs::write(&plain, "a = 1\n").unwrap();
        fs::set_permissions(&plain, fs::Permissions::from_mode(0o444)).unwrap();
        let target = dir.path().join("target.toml");
        fs::write(&target, "a = 1\n").unwrap();
        let link = dir.path().join("link.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!read_only_link(&plain));
        assert!(!read_only_link(&link));
        for path in [&plain, &link] {
            rewrite(path, |doc| doc.insert("a".into(), 2.into()).is_some()).unwrap();
        }
        assert_eq!(fs::read_to_string(&plain).unwrap(), "a = 2\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "a = 2\n");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    /// A link into a directory aoe cannot write, as `/nix/store` is, counts even when the file has write bits.
    #[cfg(unix)]
    #[test]
    fn a_link_into_a_read_only_directory_is_read_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("store");
        fs::create_dir(&store).unwrap();
        fs::write(store.join("config.toml"), "a = 1\n").unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        let link = dir.path().join("config.toml");
        std::os::unix::fs::symlink(store.join("config.toml"), &link).unwrap();
        // Root can write anywhere, so the directory check means nothing there.
        let root = nix::unistd::geteuid().is_root();
        assert_eq!(read_only_link(&link), !root);
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn changed_keys_name_each_key_without_its_value() {
        let before: toml::Table =
            "[session]\nagent_status_hooks = false\nkeep = 1\n[x]\ny = 'secret'\n"
                .parse()
                .unwrap();
        let after: toml::Table = "[session]\nagent_hooks = false\nkeep = 1\n[x]\ny = 'other'\n"
            .parse()
            .unwrap();
        let mut keys = Vec::new();
        changed_keys(&before, &after, "", &mut keys);
        assert_eq!(
            keys,
            [
                "-session.agent_status_hooks",
                "+session.agent_hooks",
                "~x.y"
            ]
        );
    }
}
