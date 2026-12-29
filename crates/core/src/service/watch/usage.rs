//! Only session facts cross a writer transaction. Resolve aliases and probe
//! the host outside it, then compare the snapshot at the native claim.
use super::{Directory, WatchHost, changed};
use crate::model::{Liveness, ObjectId, SessionId};
use crate::service::{Services, scope};
use crate::store::{self, StoreRead};
use crate::{BrotError, ports::FsPort};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(in crate::service) fn cwd_key(id: SessionId) -> String {
    format!("watch.v1.cwd.{}", id.0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Active {
    id: SessionId,
    relevant: bool,
    paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::service) struct Sessions(Vec<Active>);

/// Check both the reported name and the nearest existing physical ancestor.
/// A stale unrelated directory should not freeze every watch on the machine.
fn inside(dir: &Directory, path: &Path, fs: &dyn FsPort) -> Result<bool, BrotError> {
    if path.starts_with(&dir.path) {
        return Ok(true);
    }
    if !path.is_absolute() {
        return Err(changed("session has a relative working directory"));
    }
    for ancestor in path.ancestors() {
        let resolved = match fs.realpath(ancestor) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(changed(format!("cannot resolve session directory: {e}"))),
        };
        if resolved.starts_with(&dir.path) {
            return Ok(true);
        }
        for part in resolved.ancestors() {
            let id = fs
                .file_id(part)
                .map_err(changed)?
                .ok_or_else(|| changed("session directory changed during inspection"))?;
            if (id.dev, id.ino) == (dir.dev, dir.ino) {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    Err(changed("cannot resolve session directory"))
}

pub(in crate::service) struct Footprint<'a> {
    pub directory: &'a Directory,
    pub admin: Option<&'a Directory>,
    pub objects: Vec<ObjectId>,
    pub session: Option<SessionId>,
}

impl Footprint<'_> {
    pub fn read(&self, r: &dyn StoreRead) -> Result<Sessions, BrotError> {
        let mut owners = BTreeSet::new();
        for id in &self.objects {
            owners.extend(scope::object_owners(r, *id)?);
        }
        if let Some(id) = self.session {
            if r.session(id)?.is_none() {
                return Err(changed("named session disappeared"));
            }
            owners.insert(id);
        }
        let related = scope::verified_successors(r, owners)?;
        let mut active = Vec::new();
        for s in r.sessions()? {
            if s.liveness == Liveness::Ended {
                continue;
            }
            let mut paths: Vec<PathBuf> = s.start_cwd.map(PathBuf::from).into_iter().collect();
            if let Some(data) = r.meta_get(&cwd_key(s.id))? {
                let (started, anchors): (String, Vec<PathBuf>) =
                    serde_json::from_str(&data).map_err(changed)?;
                if s.started_at == started {
                    paths.extend(anchors);
                }
            }
            paths.sort();
            paths.dedup();
            active.push(Active {
                id: s.id,
                relevant: related.contains(&s.id),
                paths,
            });
        }
        Ok(Sessions(active))
    }

    pub fn session_users(
        &self,
        fs: &dyn FsPort,
        snapshot: &Sessions,
    ) -> Result<Vec<SessionId>, BrotError> {
        let mut users = Vec::new();
        for s in &snapshot.0 {
            let mut relevant = s.relevant;
            'paths: for path in &s.paths {
                for dir in std::iter::once(self.directory).chain(self.admin) {
                    if relevant || inside(dir, path, fs)? {
                        relevant = true;
                        break 'paths;
                    }
                }
            }
            if relevant {
                users.push(s.id)
            }
        }
        Ok(users)
    }

    pub fn check(
        &self,
        svc: &Services<'_>,
        host: &dyn WatchHost,
    ) -> Result<(Sessions, Option<String>), BrotError> {
        let snapshot = store::read(svc.store, |r| self.read(r))?;
        let users = self.session_users(svc.ports.fs, &snapshot)?;
        let reason = if let Some(id) = users.first() {
            Some(format!("{id} has not explicitly ended"))
        } else if let Some(reason) = self.directory.check(svc.ports.fs, host)? {
            Some(reason)
        } else if let Some(admin) = self.admin {
            admin
                .check(svc.ports.fs, host)?
                .map(|r| format!("private Git {r}"))
        } else {
            None
        };
        Ok((snapshot, reason))
    }
}
