use std::collections::VecDeque;
use std::io;
use std::path::{Component, Path, PathBuf};

pub fn use_prebuilt_frontend(src: Option<&std::ffi::OsStr>, dst: &Path) -> io::Result<bool> {
    let Some(src) = src else {
        return Ok(false);
    };
    let src = Path::new(src);
    eprintln!(
        "Using pre-built web frontend from AOE_WEB_DIST={}",
        src.display()
    );
    replace_frontend(src, dst)?;
    Ok(true)
}

fn replace_frontend(src: &Path, dst: &Path) -> io::Result<()> {
    let src = validate_source(src, dst)?;
    if dst.exists() {
        std::fs::remove_dir_all(dst)?;
    }
    copy_dir(&src, dst)
}

fn validate_source(src: &Path, dst: &Path) -> io::Result<PathBuf> {
    let src = src.canonicalize()?;
    let output = match dst.canonicalize() {
        Ok(output) => output,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = dst.parent().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "output must have a parent")
            })?;
            let name = dst.file_name().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "output must have a name")
            })?;
            parent.canonicalize()?.join(name)
        }
        Err(error) => return Err(error),
    };
    // Either overlap deletes the input or copies the output back into itself.
    if src.starts_with(&output) || output.starts_with(&src) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "AOE_WEB_DIST {} overlaps output {}",
                src.display(),
                output.display(),
            ),
        ));
    }
    if !src.join("index.html").is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "AOE_WEB_DIST {} must contain an index.html file",
                src.display(),
            ),
        ));
    }
    validate_entrypoint(&src.join("index.html"), &output)?;
    Ok(src)
}

fn validate_entrypoint(entrypoint: &Path, output: &Path) -> io::Result<()> {
    let mut pending: VecDeque<_> = entrypoint
        .components()
        .map(|part| part.as_os_str().to_os_string())
        .collect();
    let mut resolved = PathBuf::new();
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        let component = Path::new(&part);
        match component.components().next() {
            Some(Component::ParentDir) => {
                resolved.pop();
            }
            Some(Component::CurDir) => continue,
            Some(Component::Prefix(_)) => {
                resolved.push(component);
                continue;
            }
            _ => resolved.push(component),
        }
        if resolved.starts_with(output) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "AOE_WEB_DIST entrypoint path {} depends on output {}",
                    resolved.display(),
                    output.display(),
                ),
            ));
        }
        let metadata = std::fs::symlink_metadata(&resolved)?;
        if metadata.file_type().is_symlink() {
            if links == 64 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "too many symlinks in AOE_WEB_DIST entrypoint",
                ));
            }
            links += 1;
            let target = std::fs::read_link(&resolved)?;
            resolved.pop();
            if target.is_absolute() {
                resolved.clear();
            }
            for part in target.components().rev() {
                pending.push_front(part.as_os_str().to_os_string());
            }
        } else if !pending.is_empty() && !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "AOE_WEB_DIST entrypoint traverses a non-directory",
            ));
        }
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let dst_path = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dst_path)?;
        } else {
            std::fs::copy(entry.path(), dst_path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn present_non_utf8_input_never_selects_the_normal_build() -> io::Result<()> {
        use std::os::unix::ffi::OsStringExt;

        for valid in [true, false] {
            let root = tempfile::tempdir()?;
            let name = if valid {
                std::ffi::OsString::from("prebuilt")
            } else {
                std::ffi::OsString::from_vec(b"prebuilt-\xff".to_vec())
            };
            let source = root.path().join(name);
            let output = root.path().join("web/dist");
            std::fs::create_dir_all(&output)?;
            std::fs::write(output.join("index.html"), b"previous frontend")?;
            assert!(!use_prebuilt_frontend(None, &output)?);
            assert_eq!(
                std::fs::read(output.join("index.html"))?,
                b"previous frontend"
            );
            if valid {
                std::fs::create_dir(&source)?;
                std::fs::write(source.join("index.html"), b"new frontend")?;
            }
            let result = use_prebuilt_frontend(Some(source.as_os_str()), &output);
            let expected = if valid {
                assert!(result?);
                assert_eq!(std::fs::read(source.join("index.html"))?, b"new frontend");
                b"new frontend".as_slice()
            } else {
                assert!(result.is_err());
                b"previous frontend".as_slice()
            };
            assert_eq!(std::fs::read(output.join("index.html"))?, expected);
        }
        Ok(())
    }

    #[test]
    fn invalid_prebuilt_sources_leave_existing_output_untouched() -> io::Result<()> {
        for case in [
            "same",
            "nested",
            "ancestor",
            "missing_index",
            "index_directory",
            "missing_source",
        ] {
            let root = tempfile::tempdir()?;
            let output = root.path().join("web/dist");
            std::fs::create_dir_all(&output)?;
            std::fs::write(output.join("index.html"), b"previous frontend")?;
            let source = match case {
                "same" => output.clone(),
                "nested" => output.join("assets/prebuilt"),
                "ancestor" => root.path().join("web"),
                _ => root.path().join("prebuilt"),
            };
            if case != "missing_source" {
                std::fs::create_dir_all(&source)?;
                match case {
                    "same" | "missing_index" => {}
                    "index_directory" => std::fs::create_dir(source.join("index.html"))?,
                    _ => std::fs::write(source.join("index.html"), b"new frontend")?,
                }
            }
            let result = replace_frontend(&source, &output);
            assert!(result.is_err(), "{case}");
            assert_eq!(
                std::fs::read(output.join("index.html"))?,
                b"previous frontend",
                "{case}"
            );
            if matches!(case, "nested" | "ancestor") {
                assert_eq!(
                    std::fs::read(source.join("index.html"))?,
                    b"new frontend",
                    "{case}"
                );
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn canonical_aliases_cannot_hide_overlap() -> io::Result<()> {
        for nested in [false, true] {
            let root = tempfile::tempdir()?;
            let output = root.path().join("web/dist");
            std::fs::create_dir_all(&output)?;
            std::fs::write(output.join("index.html"), b"previous frontend")?;
            let source = if nested {
                output.join("nested")
            } else {
                output.clone()
            };
            if nested {
                std::fs::create_dir(&source)?;
                std::fs::write(source.join("index.html"), b"new frontend")?;
            }
            let alias = root.path().join("alias");
            std::os::unix::fs::symlink(&source, &alias)?;
            assert!(replace_frontend(&alias, &output).is_err());
            assert_eq!(
                std::fs::read(output.join("index.html"))?,
                b"previous frontend"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn entrypoint_symlink_must_not_depend_on_removed_output() -> io::Result<()> {
        for case in [
            "direct_output",
            "indirect_output",
            "directory_alias_in_output",
            "dotdot_through_output",
            "safe_direct",
            "safe_two_hop",
        ] {
            let root = tempfile::tempdir()?;
            let source = root.path().join("prebuilt");
            let output = root.path().join("web/dist");
            std::fs::create_dir_all(&source)?;
            std::fs::create_dir_all(output.join("assets"))?;
            std::fs::write(output.join("index.html"), b"previous frontend")?;
            std::fs::write(output.join("assets/bundle.js"), b"previous asset")?;
            let independent = root.path().join("snapshot/index.html");
            std::fs::create_dir_all(independent.parent().unwrap())?;
            std::fs::write(&independent, b"new frontend")?;
            let target = match case {
                "direct_output" => output.join("index.html"),
                "indirect_output" => {
                    let alias = output.join("entry-alias.html");
                    std::os::unix::fs::symlink("../../snapshot/index.html", &alias)?;
                    alias
                }
                "directory_alias_in_output" => {
                    let alias = root.path().join("outside-directory");
                    let intermediate = output.join("directory-alias");
                    std::os::unix::fs::symlink(independent.parent().unwrap(), &intermediate)?;
                    std::os::unix::fs::symlink(&intermediate, &alias)?;
                    alias.join("index.html")
                }
                "dotdot_through_output" => output.join("../../snapshot/index.html"),
                "safe_two_hop" => {
                    std::os::unix::fs::symlink(
                        "snapshot/index.html",
                        root.path().join("safe-alias.html"),
                    )?;
                    PathBuf::from("../safe-alias.html")
                }
                _ => independent.clone(),
            };
            let entrypoint = source.join("index.html");
            std::os::unix::fs::symlink(&target, &entrypoint)?;
            let source_bytes = std::fs::read(&entrypoint)?;
            if case != "direct_output" {
                assert_eq!(
                    entrypoint.canonicalize()?,
                    independent.canonicalize()?,
                    "{case}"
                );
            }
            let result = replace_frontend(&source, &output);
            let expected = if case.starts_with("safe_") {
                result?;
                assert!(!output.join("assets/bundle.js").exists(), "{case}");
                b"new frontend".as_slice()
            } else {
                assert!(result.is_err(), "{case}");
                assert_eq!(
                    std::fs::read(output.join("assets/bundle.js"))?,
                    b"previous asset",
                    "{case}"
                );
                b"previous frontend".as_slice()
            };
            assert_eq!(
                std::fs::read(output.join("index.html"))?,
                expected,
                "{case}"
            );
            assert_eq!(std::fs::read(&entrypoint)?, source_bytes, "{case}");
            assert_eq!(std::fs::read_link(&entrypoint)?, target, "{case}");
            assert_eq!(std::fs::read(&independent)?, b"new frontend", "{case}");
        }
        Ok(())
    }

    #[test]
    fn independent_prebuilt_source_replaces_or_creates_output() -> io::Result<()> {
        for existing_output in [false, true] {
            let root = tempfile::tempdir()?;
            let source = root.path().join("web/dist-prebuilt");
            let output = root.path().join("web/dist");
            std::fs::create_dir_all(source.join("assets"))?;
            std::fs::create_dir_all(output.parent().unwrap())?;
            std::fs::write(source.join("index.html"), b"new frontend")?;
            std::fs::write(source.join("assets/bundle.js"), b"bundle\0bytes")?;
            if existing_output {
                std::fs::create_dir(&output)?;
                std::fs::write(output.join("stale"), b"old frontend")?;
            }
            replace_frontend(&source, &output)?;
            assert_eq!(std::fs::read(output.join("index.html"))?, b"new frontend");
            assert_eq!(
                std::fs::read(output.join("assets/bundle.js"))?,
                b"bundle\0bytes"
            );
            assert!(!output.join("stale").exists());
            assert_eq!(std::fs::read(source.join("index.html"))?, b"new frontend");
        }
        Ok(())
    }
}
