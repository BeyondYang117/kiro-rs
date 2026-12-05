/// 在原文件同目录写入并同步临时文件，再原子替换；失败时保留原文件。
pub(crate) fn atomic_write(path: &std::path::Path, json: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::fs::{self, OpenOptions};
    use std::io::Write;

    // 保留符号链接，替换其目标文件。
    let target = if path.exists() {
        fs::canonicalize(path)?
    } else {
        path.to_path_buf()
    };
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let filename = target
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("路径不是文件"))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        filename.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;

        file.write_all(json)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &target)?;
        #[cfg(unix)]
        if let Err(error) = fs::File::open(parent).and_then(|directory| directory.sync_all()) {
            tracing::warn!("文件已替换，但目录同步失败: {error}");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.with_context(|| format!("原子写入文件失败: {}", path.display()))
}

/// Tighten existing secret files, following the same symlink target as reads/writes.
/// Permission errors are fatal: never silently continue with a public secret file.
pub(crate) fn restrict_file(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::other("secret path must be a regular file"));
        }
        if file.metadata()?.permissions().mode() & 0o7777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path; // Windows ACLs must be provisioned by the operator.
    Ok(())
}

pub(crate) fn restrict_sqlite(path: &std::path::Path) -> std::io::Result<()> {
    // SQLite resolves database symlinks before choosing WAL/SHM names.
    let target = std::fs::canonicalize(path)?;
    let path = target.as_path();
    restrict_file(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        match restrict_file(std::path::Path::new(&name)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            result => result?,
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn sqlite_symlink_restricts_target_sidecars_without_changing_evidence_bytes() {
        let root = std::env::temp_dir().join(format!("kiro-sqlite-mode-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let target = root.join("actual.sqlite3");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = root.join(format!("actual.sqlite3{suffix}"));
            std::fs::write(&path, b"synthetic evidence bytes").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).unwrap();
        }
        let alias = root.join("alias.sqlite3");
        symlink(target, &alias).unwrap();
        restrict_sqlite(&alias).unwrap();
        assert!(
            std::fs::symlink_metadata(&alias)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = root.join(format!("actual.sqlite3{suffix}"));
            assert_eq!(std::fs::read(&path).unwrap(), b"synthetic evidence bytes");
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
