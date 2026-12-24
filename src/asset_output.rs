//! Production OS adapter for [`AssetOutputPort`] (`brot skill generate`).
//!
//! Writes generated assets one-way under an explicit output directory using
//! symlink-refusing component checks and atomic temp-file replacement, and
//! reads existing files non-blocking with a bounded size cap for `--check`.

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bitrot_sanitation_core::skill::generator::{
    AssetFileState, AssetOutputPort, validate_rel_path,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Maximum bytes read from an existing generated asset during `--check` (2 MiB).
const MAX_ASSET_BYTES: u64 = 2 * 1024 * 1024;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// OS filesystem adapter for [`AssetOutputPort`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAssetOutput;

struct TempGuard(Option<PathBuf>);

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Normalize an output root path by stripping trailing separators and `.`
/// components (`bundle/`, `bundle/.`, `bundle/./.`) so POSIX `lstat`
/// (`fs::symlink_metadata`) inspects the symlink itself rather than
/// dereferencing through it.
fn normalize_root(root: &Path) -> PathBuf {
    root.components().collect()
}

fn check_existing_root(root: &Path) -> Result<bool, AssetFileState> {
    match fs::symlink_metadata(root) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                Err(AssetFileState::Symlink)
            } else if !meta.is_dir() {
                Err(AssetFileState::NotAFile(
                    "output root is not a directory".to_owned(),
                ))
            } else {
                Ok(true)
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(AssetFileState::NotAFile(format!(
            "cannot inspect output root: {e}"
        ))),
    }
}

impl AssetOutputPort for SystemAssetOutput {
    fn read_asset(&self, root: &Path, rel_path: &str) -> Result<AssetFileState, BrotError> {
        validate_rel_path(rel_path)?;
        let root = normalize_root(root);
        match check_existing_root(&root) {
            Ok(false) => return Ok(AssetFileState::Missing),
            Ok(true) => {}
            Err(state) => return Ok(state),
        }

        let segments: Vec<&str> = rel_path.split('/').collect();
        let mut cursor = root;
        for (idx, seg) in segments.iter().enumerate() {
            cursor.push(seg);
            let is_last = idx + 1 == segments.len();
            let meta = match fs::symlink_metadata(&cursor) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(AssetFileState::Missing),
                Err(e) => {
                    return Ok(AssetFileState::NotAFile(format!(
                        "cannot inspect path: {e}"
                    )));
                }
            };
            if meta.file_type().is_symlink() {
                return Ok(AssetFileState::Symlink);
            }
            if !is_last {
                if !meta.is_dir() {
                    return Ok(AssetFileState::NotAFile(
                        "intermediate component is not a directory".to_owned(),
                    ));
                }
            } else if !meta.is_file() {
                return Ok(AssetFileState::NotAFile(
                    "destination is not a regular file".to_owned(),
                ));
            }
        }

        let mut opts = OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = match opts.open(&cursor) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(AssetFileState::Missing),
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(AssetFileState::Symlink),
            Err(e) => {
                return Ok(AssetFileState::NotAFile(format!("cannot open file: {e}")));
            }
        };
        let meta = file
            .metadata()
            .map_err(|e| BrotError::new(ErrorCode::Io, format!("cannot stat asset: {e}")))?;
        if !meta.is_file() {
            return Ok(AssetFileState::NotAFile(
                "destination is not a regular file".to_owned(),
            ));
        }
        let mut buf = Vec::new();
        file.take(MAX_ASSET_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| BrotError::new(ErrorCode::Io, format!("cannot read asset: {e}")))?;
        if (buf.len() as u64) > MAX_ASSET_BYTES {
            return Ok(AssetFileState::NotAFile(
                "existing file exceeds 2 MiB asset size limit".to_owned(),
            ));
        }
        match String::from_utf8(buf) {
            Ok(text) => Ok(AssetFileState::File(text)),
            Err(_) => Ok(AssetFileState::NotAFile(
                "existing file is not valid UTF-8".to_owned(),
            )),
        }
    }

    fn write_asset(&self, root: &Path, rel_path: &str, content: &str) -> Result<(), BrotError> {
        validate_rel_path(rel_path)?;
        let root = normalize_root(root);
        match check_existing_root(&root) {
            Ok(true) => {}
            Ok(false) => {
                fs::create_dir_all(&root).map_err(|e| {
                    BrotError::new(ErrorCode::Io, format!("cannot create output root: {e}"))
                })?;
            }
            Err(AssetFileState::Symlink) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    "refusing to write generated assets into a symlinked output root",
                ));
            }
            Err(AssetFileState::NotAFile(why)) | Err(AssetFileState::File(why)) => {
                return Err(BrotError::new(ErrorCode::Io, why));
            }
            Err(AssetFileState::Missing) => {}
        }

        let segments: Vec<&str> = rel_path.split('/').collect();
        let mut parent = root;
        for seg in &segments[..segments.len() - 1] {
            parent.push(seg);
            match fs::symlink_metadata(&parent) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(BrotError::new(
                        ErrorCode::Io,
                        format!(
                            "refusing to create generated asset through symlinked directory '{rel_path}'"
                        ),
                    ));
                }
                Ok(m) if !m.is_dir() => {
                    return Err(BrotError::new(
                        ErrorCode::Io,
                        format!(
                            "cannot write generated asset '{rel_path}': parent path is not a directory"
                        ),
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&parent).map_err(|err| {
                        BrotError::new(
                            ErrorCode::Io,
                            format!("cannot create directory for '{rel_path}': {err}"),
                        )
                    })?;
                }
                Err(e) => {
                    return Err(BrotError::new(
                        ErrorCode::Io,
                        format!("cannot inspect directory for '{rel_path}': {e}"),
                    ));
                }
            }
        }

        let final_name = segments[segments.len() - 1];
        let dest = parent.join(final_name);
        if let Ok(m) = fs::symlink_metadata(&dest) {
            if m.file_type().is_symlink() {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("refusing to overwrite symlinked asset '{rel_path}'"),
                ));
            }
            if !m.is_file() {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("refusing to overwrite non-file asset '{rel_path}'"),
                ));
            }
        }

        let (tmp_path, mut tmp_file) = create_temp_file(&parent, final_name)?;
        let mut guard = TempGuard(Some(tmp_path.clone()));
        tmp_file
            .write_all(content.as_bytes())
            .and_then(|()| tmp_file.sync_all())
            .map_err(|e| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("cannot write generated asset '{rel_path}': {e}"),
                )
            })?;
        drop(tmp_file);

        fs::rename(&tmp_path, &dest).map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("cannot replace generated asset '{rel_path}': {e}"),
            )
        })?;
        guard.0 = None;
        Ok(())
    }
}

fn create_temp_file(parent: &Path, final_name: &str) -> Result<(PathBuf, File), BrotError> {
    let pid = std::process::id();
    for _ in 0..32 {
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = parent.join(format!(".{final_name}.brot-gen-{pid}-{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o644).custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&tmp_path) {
            Ok(file) => return Ok((tmp_path, file)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("cannot create temporary asset file: {e}"),
                ));
            }
        }
    }
    Err(BrotError::new(
        ErrorCode::Io,
        "could not allocate unique temporary asset file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitrot_sanitation_core::skill::generator::{
        AssetSyncStatus, AssetTarget, run_generate_check, run_generate_write,
    };

    #[test]
    fn system_asset_output_writes_checks_and_refuses_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "brot-asset-out-test-{}-{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&base);
        let out = base.join("bundle");

        let port = SystemAssetOutput;
        let written = run_generate_write(&port, &out, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(written.in_sync);
        assert!(
            written
                .assets
                .iter()
                .all(|a| a.status == AssetSyncStatus::Created)
        );

        let checked = run_generate_check(&port, &out, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(checked.in_sync);

        #[cfg(unix)]
        {
            let sym_out = base.join("sym-bundle");
            std::os::unix::fs::symlink(&out, &sym_out).unwrap();
            let sym_slash = PathBuf::from(format!("{}/", sym_out.display()));
            let sym_dot = PathBuf::from(format!("{}/.", sym_out.display()));
            let sym_dot_slash = PathBuf::from(format!("{}/./.", sym_out.display()));
            for spelling in [&sym_out, &sym_slash, &sym_dot, &sym_dot_slash] {
                assert!(
                    run_generate_write(&port, spelling, AssetTarget::Plugin, &[], &[]).is_err(),
                    "write must refuse symlinked root spelling {}",
                    spelling.display()
                );
                assert!(
                    run_generate_check(&port, spelling, AssetTarget::Plugin, &[], &[]).is_err(),
                    "check must refuse symlinked root spelling {}",
                    spelling.display()
                );
            }

            // Symlinked file inside real root is refused.
            let target = out.join("compat.toml");
            fs::remove_file(&target).unwrap();
            let outside = base.join("outside.toml");
            fs::write(&outside, "outside\n").unwrap();
            std::os::unix::fs::symlink(&outside, &target).unwrap();
            assert!(run_generate_write(&port, &out, AssetTarget::Plugin, &[], &[]).is_err());
            assert_eq!(fs::read_to_string(&outside).unwrap(), "outside\n");
        }

        let _ = fs::remove_dir_all(&base);
    }
}
