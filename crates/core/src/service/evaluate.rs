//! Checked-blocker references (P03-T07) and `blocker evaluate` (P03-T05;
//! design §8.2, FR-STAT-5, FR-STAT-8).

use std::path::Path;

use super::Services;
use crate::error::BrotError;
use crate::model::ConditionKind;
use crate::types::{RawLocator, branch_merged_reference};

impl Services<'_> {
    /// The canonical stored reference of a `branch-merged` or `cloud-gone`
    /// blocker, made by the owning object type (FR-OBJ-7 "exact
    /// reference").
    ///
    /// - `branch-merged`: the repository's common git dir, the branch's full
    ///   ref, and the base's full ref, resolved now with local git. The
    ///   repository is the one containing `cwd`, as for `object register
    ///   --type branch`.
    /// - `cloud-gone`: the reference must be a cloud locator.
    pub(super) fn checked_reference(
        &self,
        condition: ConditionKind,
        reference: &str,
        base: Option<&str>,
        cwd: &Path,
    ) -> Result<String, BrotError> {
        match condition {
            ConditionKind::BranchMerged => {
                let t = self.types.get("branch")?;
                let loc = t.canonicalize(&RawLocator::new(reference, cwd), &self.ports)?;
                branch_merged_reference(&loc, base, &self.ports)
            }
            ConditionKind::CloudGone => {
                let t = self.types.get("cloud")?;
                let loc = t.canonicalize(&RawLocator::new(reference, cwd), &self.ports)?;
                Ok(loc.display().to_owned())
            }
            _ => Ok(reference.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::context::Caller;
    use crate::error::ErrorCode;
    use crate::fakes::{FakeFs, FakeGit, FakeRepo, FixedClock};
    use crate::model::{ConditionKind, ObjectId, Source};
    use crate::ports::Ports;
    use crate::service::{BlockerSpec, HostFacts, RegisterRequest, Services};
    use crate::store::InMemoryStore;
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

    const FILE: &str = "/r/x/src/a.rs";

    struct World {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/r/x/.git").file(FILE);
            let git = FakeGit::new();
            git.repo(FakeRepo {
                common_dir: "/r/x/.git".into(),
                worktrees: vec!["/r/x".into()],
                remotes: [("origin".to_owned(), "https://github.com/o/x.git".to_owned())].into(),
                refs: [
                    "refs/heads/main".to_owned(),
                    "refs/heads/feat".to_owned(),
                    "refs/remotes/origin/main".to_owned(),
                ]
                .into(),
            });
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git,
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "host-a".to_owned(),
                    os_user: "s".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
            }
        }

        fn svc(&self) -> Services<'_> {
            Services {
                store: &self.store,
                types: &self.types,
                ports: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                clock: &self.clock,
                host: &self.host,
            }
        }

        fn object(&self) -> ObjectId {
            self.svc()
                .register(
                    &human(),
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(FILE, "/r/x"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
                .id
        }

        fn add(
            &self,
            condition: ConditionKind,
            reference: &str,
            base: Option<&str>,
        ) -> Result<Option<String>, crate::BrotError> {
            let o = self.object();
            self.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Checked {
                        condition,
                        reference: reference.to_owned(),
                        base: base.map(str::to_owned),
                    },
                    Path::new("/r/x/src"),
                )
                .map(|b| b.reference)
        }
    }

    fn human() -> Caller {
        Caller {
            session: None,
            source: Source::Human,
        }
    }

    #[test]
    fn branch_merged_stores_repository_full_ref_and_base() {
        let w = World::new();
        let want = "refs/heads/feat into refs/heads/main in /r/x/.git";
        let add = |r, b| w.add(ConditionKind::BranchMerged, r, b);
        assert_eq!(add("feat", Some("main")).unwrap().as_deref(), Some(want));
        assert_eq!(
            add("refs/heads/feat", Some("refs/heads/main"))
                .unwrap()
                .as_deref(),
            Some(want)
        );
        let e = add("feat", None).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "no base and no origin/HEAD");
        let e = add("feat", Some("nope")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "unknown base");
        w.git
            .symbolic("refs/remotes/origin/HEAD", "refs/remotes/origin/main");
        assert_eq!(
            add("feat", None).unwrap().as_deref(),
            Some("refs/heads/feat into refs/remotes/origin/main in /r/x/.git")
        );
    }

    #[test]
    fn cloud_gone_needs_a_cloud_locator() {
        let w = World::new();
        let add = |r| w.add(ConditionKind::CloudGone, r, None);
        assert_eq!(
            add("  gcp/p/us-central1/run.service/api/v2 ")
                .unwrap()
                .as_deref(),
            Some("gcp/p/us-central1/run.service/api/v2")
        );
        for bad in ["api", "gcp/p/us-central1/run.service", "gcp//r/t/id"] {
            assert_eq!(add(bad).unwrap_err().code, ErrorCode::Usage, "{bad}");
        }
    }

    #[test]
    fn base_applies_only_to_branch_merged() {
        let w = World::new();
        let e = w
            .add(ConditionKind::PathAbsent, FILE, Some("main"))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
    }
}
