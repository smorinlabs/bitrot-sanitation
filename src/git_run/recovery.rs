//! A bundle must import into an empty repository without borrowing any objects.
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;

use super::{GitClass, GitRunPort};
use bitrot_sanitation_core::clean::git::call;

fn name(path: &Path) -> io::Result<&str> {
    path.to_str()
        .ok_or_else(|| io::Error::other("invalid recovery path"))
}

fn git(runner: &dyn GitRunPort, cwd: &Path, args: &[&str]) -> io::Result<String> {
    let mut cmd = call::plain(cwd, GitClass::Completeness, args);
    cmd.config = &[
        ("core.hooksPath", "/dev/null"),
        ("transfer.fsckObjects", "true"),
    ];
    call::stdout(runner, &cmd).map_err(|e| io::Error::other(e.message))
}

fn verify(
    runner: &dyn GitRunPort,
    tmp: &Path,
    path: &Path,
    refs: &[(String, String)],
) -> io::Result<()> {
    let format = match refs.first().map(|r| r.1.len()) {
        Some(40) => "--object-format=sha1",
        Some(64) => "--object-format=sha256",
        _ => return Err(io::Error::other("no valid recovery tip")),
    };
    git(
        runner,
        tmp,
        &["init", "--bare", "--template=", format, "verify.git"],
    )?;
    let repo = tmp.join("verify.git");
    let file = name(path)?;
    git(runner, &repo, &["bundle", "verify", file])?;
    let heads = git(runner, &repo, &["bundle", "unbundle", file])?;
    let mut actual: Vec<_> = heads.lines().collect();
    let mut expected: Vec<_> = refs
        .iter()
        .map(|(reference, oid)| format!("{oid} {reference}"))
        .collect();
    actual.sort_unstable();
    expected.sort();
    if actual != expected {
        return Err(io::Error::other("recovery refs changed"));
    }
    let mut args = vec!["fsck", "--full", "--no-reflogs", "--no-dangling"];
    args.extend(refs.iter().map(|(_, oid)| oid.as_str()));
    git(runner, &repo, &args)?;
    Ok(())
}

pub(super) fn bundle(
    runner: &dyn GitRunPort,
    cwd: &Path,
    path: &Path,
    refs: &[(String, String)],
    create: bool,
) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing bundle directory"))?;
    if create {
        match fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => File::open(dir.join(".."))?.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
    {
        return Err(io::Error::other(
            "recovery directory must be private and owned by this user",
        ));
    }
    let tmp = tempfile::tempdir_in(dir)?;
    if create && !path.try_exists()? {
        let staged = tmp.path().join("history.bundle");
        let mut args = vec!["bundle", "create", name(&staged)?];
        args.extend(refs.iter().map(|(reference, _)| reference.as_str()));
        git(runner, cwd, &args)?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
        File::open(&staged)?.sync_all()?;
        verify(runner, tmp.path(), &staged, refs)?;
        // Atomic publication without replacing an earlier recovery point.
        fs::hard_link(&staged, path)?;
    } else {
        let f = path.symlink_metadata()?;
        if !f.is_file() || f.uid() != meta.uid() || f.mode() & 0o077 != 0 {
            return Err(io::Error::other("unsafe recovery bundle"));
        }
        verify(runner, tmp.path(), path, refs)?;
    }
    File::open(dir)?.sync_all()
}
