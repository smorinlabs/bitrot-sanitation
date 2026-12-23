//! Fakes for the clean pipeline's small ports: locks, signals, tokens, the
//! Trash, forge effects, the `ExecHost` and test checkpoints. Lane D owns
//! them after the foundation.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::clean::{Checkpoint, PhaseMarker, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{
    BranchPrInfo, BranchProtection, CheckpointPort, DigestPort, ForgeEffects, ForgeFailure,
    LockGuard, LockMode, LockName, LockPort, PrInfo, PrState, RepoPrBatch, SignalDeferral,
    SignalPort, TokenPort, TrashPort,
};
use crate::types::ExecHost;

#[derive(Debug, Default)]
struct LockState {
    exclusive: BTreeSet<LockName>,
    shared: BTreeMap<LockName, usize>,
    elsewhere: BTreeSet<LockName>,
    failing: BTreeSet<LockName>,
    log: Vec<(LockName, LockMode, bool)>,
}

/// In-memory advisory locks. A lock "held by another process" is never
/// granted; the guards this process holds release on drop.
#[derive(Debug, Default, Clone)]
pub struct FakeLocks {
    state: Arc<Mutex<LockState>>,
}

struct FakeGuard {
    state: Arc<Mutex<LockState>>,
    name: LockName,
    mode: LockMode,
}

impl LockGuard for FakeGuard {}

impl Drop for FakeGuard {
    fn drop(&mut self) {
        let mut s = self.state.lock().expect("fake locks");
        match self.mode {
            LockMode::Exclusive => {
                s.exclusive.remove(&self.name);
            }
            LockMode::Shared => {
                if let Some(n) = s.shared.get_mut(&self.name) {
                    *n -= 1;
                    if *n == 0 {
                        s.shared.remove(&self.name);
                    }
                }
            }
        }
    }
}

impl FakeLocks {
    /// No lock held anywhere.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Another process holds `name`.
    pub fn held_elsewhere(&self, name: LockName) -> &Self {
        self.state
            .lock()
            .expect("fake locks")
            .elsewhere
            .insert(name);
        self
    }

    /// The other process released `name`.
    pub fn released_elsewhere(&self, name: LockName) -> &Self {
        self.state
            .lock()
            .expect("fake locks")
            .elsewhere
            .remove(&name);
        self
    }

    /// Make taking `name` fail with an I/O error.
    pub fn fail(&self, name: LockName) -> &Self {
        self.state.lock().expect("fake locks").failing.insert(name);
        self
    }

    /// Whether this process holds `name` now, in any mode.
    #[must_use]
    pub fn held(&self, name: LockName) -> bool {
        let s = self.state.lock().expect("fake locks");
        s.exclusive.contains(&name) || s.shared.contains_key(&name)
    }

    /// Every attempt, in order: the lock, the mode, and whether it was
    /// granted.
    #[must_use]
    pub fn log(&self) -> Vec<(LockName, LockMode, bool)> {
        self.state.lock().expect("fake locks").log.clone()
    }
}

impl LockPort for FakeLocks {
    fn try_lock(&self, name: LockName, mode: LockMode) -> io::Result<Option<Box<dyn LockGuard>>> {
        let mut s = self.state.lock().expect("fake locks");
        if s.failing.contains(&name) {
            return Err(io::Error::other(format!(
                "{}: cannot lock",
                name.file_name()
            )));
        }
        let free = !s.elsewhere.contains(&name)
            && !s.exclusive.contains(&name)
            && (mode == LockMode::Shared || !s.shared.contains_key(&name));
        s.log.push((name, mode, free));
        if !free {
            return Ok(None);
        }
        match mode {
            LockMode::Exclusive => {
                s.exclusive.insert(name);
            }
            LockMode::Shared => *s.shared.entry(name).or_default() += 1,
        }
        Ok(Some(Box::new(FakeGuard {
            state: Arc::clone(&self.state),
            name,
            mode,
        })))
    }

    fn held_elsewhere(&self, name: LockName) -> io::Result<bool> {
        let s = self.state.lock().expect("fake locks");
        if s.failing.contains(&name) {
            return Err(io::Error::other(format!(
                "{}: cannot test the lock",
                name.file_name()
            )));
        }
        Ok(s.elsewhere.contains(&name)
            || s.exclusive.contains(&name)
            || s.shared.contains_key(&name))
    }
}

/// Signals set by the test, with a count of live deferrals.
#[derive(Debug, Default, Clone)]
pub struct FakeSignals {
    pending: Arc<Mutex<Option<ErrorCode>>>,
    deferrals: Arc<AtomicUsize>,
}

struct FakeDeferral(Arc<AtomicUsize>);

impl SignalDeferral for FakeDeferral {}

impl Drop for FakeDeferral {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeSignals {
    /// No signal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A SIGINT (`BROT901`), SIGTERM (`BROT902`) or SIGHUP (`BROT903`) arrives.
    pub fn raise(&self, code: ErrorCode) -> &Self {
        *self.pending.lock().expect("fake signals") = Some(code);
        self
    }

    /// How many deferrals are held now.
    #[must_use]
    pub fn deferrals(&self) -> usize {
        self.deferrals.load(Ordering::SeqCst)
    }
}

impl SignalPort for FakeSignals {
    fn pending(&self) -> Option<ErrorCode> {
        *self.pending.lock().expect("fake signals")
    }

    fn defer(&self) -> Box<dyn SignalDeferral> {
        self.deferrals.fetch_add(1, Ordering::SeqCst);
        Box::new(FakeDeferral(Arc::clone(&self.deferrals)))
    }
}

/// Deterministic 256-bit test digest shared by [`FakeDigest`] and
/// [`FakeFs::file_digest`](crate::fakes::FakeFs) inside `crates/core`
/// without pulling cryptographic dependencies into the core crate.
///
/// Production binaries always use `SystemDigest` and `SystemFsAt::file_digest`
/// backed by `sha2::Sha256`.
#[must_use]
pub(crate) fn fake_digest256(bytes: &[u8]) -> [u8; 32] {
    const SEEDS: [u64; 4] = [
        0xcbf2_9ce4_8422_2325,
        0x9e37_79b9_7f4a_7c15,
        0xbf58_476d_1ce4_e5b9,
        0x94d0_49bb_1331_11eb,
    ];
    let mut lanes = SEEDS;
    for (idx, &b) in bytes.iter().enumerate() {
        let idx64 = idx as u64;
        for (lane_i, state) in lanes.iter_mut().enumerate() {
            let mix = u64::from(b)
                .wrapping_add(idx64.wrapping_mul(0x517c_c1b7_2722_0a95))
                .wrapping_add((lane_i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
            *state ^= mix;
            *state = state.wrapping_mul(0x0000_0100_0000_01b3).rotate_left(13);
        }
    }
    let len = bytes.len() as u64;
    let mut out = [0u8; 32];
    for (i, state) in lanes.iter_mut().enumerate() {
        *state ^= len.wrapping_mul(0x94d0_49bb_1331_11eb ^ (i as u64));
        *state ^= *state >> 30;
        *state = state.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        *state ^= *state >> 27;
        *state = state.wrapping_mul(0x94d0_49bb_1331_11eb);
        *state ^= *state >> 31;
        out[i * 8..(i + 1) * 8].copy_from_slice(&state.to_be_bytes());
    }
    out
}

/// Deterministic in-memory [`DigestPort`] fake for unit tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct FakeDigest;

impl FakeDigest {
    /// Create a deterministic fake digest port.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl DigestPort for FakeDigest {
    fn sha256(&self, bytes: &[u8]) -> [u8; 32] {
        fake_digest256(bytes)
    }
}

/// Tokens `00…01`, `00…02`, … in order.
#[derive(Debug, Default)]
pub struct FixedTokens {
    next: AtomicUsize,
}

impl FixedTokens {
    /// Start at 1.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl TokenPort for FixedTokens {
    fn token(&self) -> String {
        format!("{:032x}", self.next.fetch_add(1, Ordering::SeqCst) + 1)
    }
}

/// What a test runs when the fake Trash takes a path.
type TrashHook = Box<dyn Fn(&Path) + Send + Sync>;

/// A Trash that records what it was given.
pub struct FakeTrash {
    supported: bool,
    trashed: Mutex<Vec<PathBuf>>,
    failing: Mutex<bool>,
    hooks: Mutex<Vec<TrashHook>>,
}

impl std::fmt::Debug for FakeTrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeTrash")
            .field("supported", &self.supported)
            .field("trashed", &self.trashed)
            .finish_non_exhaustive()
    }
}

impl Default for FakeTrash {
    fn default() -> Self {
        Self {
            supported: true,
            trashed: Mutex::new(Vec::new()),
            failing: Mutex::new(false),
            hooks: Mutex::new(Vec::new()),
        }
    }
}

impl FakeTrash {
    /// A supported Trash (macOS).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// No Trash on this platform (Linux).
    #[must_use]
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            ..Self::default()
        }
    }

    /// Make every later call fail.
    pub fn fail(&self) -> &Self {
        *self.failing.lock().expect("fake trash") = true;
        self
    }

    /// Run `f` with each path the Trash accepts: what the real Trash does
    /// besides answering (the entry leaves its place in the test's file
    /// system).
    pub fn then(&self, f: impl Fn(&Path) + Send + Sync + 'static) -> &Self {
        self.hooks.lock().expect("fake trash").push(Box::new(f));
        self
    }

    /// The paths given, in order.
    #[must_use]
    pub fn trashed(&self) -> Vec<PathBuf> {
        self.trashed.lock().expect("fake trash").clone()
    }
}

impl TrashPort for FakeTrash {
    fn supported(&self) -> bool {
        self.supported
    }

    fn trash(&self, path: &Path) -> io::Result<()> {
        if !self.supported {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "no Trash here"));
        }
        if *self.failing.lock().expect("fake trash") {
            return Err(io::Error::other("the Trash refused"));
        }
        self.trashed
            .lock()
            .expect("fake trash")
            .push(path.to_path_buf());
        for f in self.hooks.lock().expect("fake trash").iter() {
            f(path);
        }
        Ok(())
    }
}

/// PR states by URL; `pr_close` closes an open PR without removing its
/// recorded remote head branch. Every call is logged.
#[derive(Debug, Default)]
pub struct FakeForgeEffects {
    states: Mutex<BTreeMap<String, PrState>>,
    head_refs: Mutex<BTreeMap<String, String>>,
    branch_prs: Mutex<BTreeMap<(String, String), Vec<BranchPrInfo>>>,
    repo_batches: Mutex<BTreeMap<String, RepoPrBatch>>,
    base_prs: Mutex<BTreeMap<(String, String), Vec<BranchPrInfo>>>,
    protections: Mutex<BTreeMap<(String, String), Result<BranchProtection, ForgeFailure>>>,
    failure: Mutex<Option<ForgeFailure>>,
    calls: Mutex<Vec<(String, String)>>,
}

impl FakeForgeEffects {
    /// No PRs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the state of the PR at `url`.
    pub fn pr(&self, url: &str, state: PrState) -> &Self {
        self.states
            .lock()
            .expect("fake forge effects")
            .insert(url.to_owned(), state);
        self
    }

    /// Set the state and remote head branch name (`headRefName`) of the PR at `url`.
    pub fn pr_with_head_ref(&self, url: &str, state: PrState, head_ref: &str) -> &Self {
        self.pr(url, state);
        self.head_refs
            .lock()
            .expect("fake forge effects")
            .insert(url.to_owned(), head_ref.to_owned());
        self
    }

    /// The preserved remote head branch recorded for `url`, if any.
    #[must_use]
    pub fn head_ref(&self, url: &str) -> Option<String> {
        self.head_refs
            .lock()
            .expect("fake forge effects")
            .get(url)
            .cloned()
    }

    /// Record the pull requests returned by [`ForgeEffects::prs_for_branch`]
    /// for `(repo_slug, branch)`.
    pub fn branch_prs(&self, repo_slug: &str, branch: &str, prs: Vec<BranchPrInfo>) -> &Self {
        self.branch_prs
            .lock()
            .expect("fake forge effects")
            .insert((repo_slug.to_owned(), branch.to_owned()), prs);
        self
    }

    /// Append one pull request to the list returned by
    /// [`ForgeEffects::prs_for_branch`] for `(repo_slug, branch)`.
    pub fn add_branch_pr(&self, repo_slug: &str, branch: &str, pr: BranchPrInfo) -> &Self {
        self.branch_prs
            .lock()
            .expect("fake forge effects")
            .entry((repo_slug.to_owned(), branch.to_owned()))
            .or_default()
            .push(pr);
        self
    }

    /// Record a repository-wide PR batch returned by [`ForgeEffects::repo_prs`].
    pub fn repo_prs_batch(&self, repo_slug: &str, batch: RepoPrBatch) -> &Self {
        self.repo_batches
            .lock()
            .expect("fake forge effects")
            .insert(repo_slug.to_owned(), batch);
        self
    }

    /// Record open stacked PRs targeting `base_branch` in `repo_slug`.
    pub fn base_prs(&self, repo_slug: &str, base_branch: &str, prs: Vec<BranchPrInfo>) -> &Self {
        self.base_prs
            .lock()
            .expect("fake forge effects")
            .insert((repo_slug.to_owned(), base_branch.to_owned()), prs);
        self
    }

    /// Record GitHub branch protection/ruleset state for `(repo_slug, branch)`.
    pub fn branch_protection_result(
        &self,
        repo_slug: &str,
        branch: &str,
        result: Result<BranchProtection, ForgeFailure>,
    ) -> &Self {
        self.protections
            .lock()
            .expect("fake forge effects")
            .insert((repo_slug.to_owned(), branch.to_owned()), result);
        self
    }

    /// Make every later call fail with `failure`.
    pub fn fail(&self, failure: ForgeFailure) -> &Self {
        *self.failure.lock().expect("fake forge effects") = Some(failure);
        self
    }

    /// Every call as `(verb, url)`, in order (`view`, `close`).
    #[must_use]
    pub fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().expect("fake forge effects").clone()
    }

    fn enter(&self, verb: &str, url: &str) -> Result<(), ForgeFailure> {
        self.calls
            .lock()
            .expect("fake forge effects")
            .push((verb.to_owned(), url.to_owned()));
        match self.failure.lock().expect("fake forge effects").clone() {
            Some(f) => Err(f),
            None => Ok(()),
        }
    }
}

impl ForgeEffects for FakeForgeEffects {
    fn pr_view(&self, url: &str) -> Result<PrState, ForgeFailure> {
        self.enter("view", url)?;
        self.states
            .lock()
            .expect("fake forge effects")
            .get(url)
            .copied()
            .ok_or_else(|| ForgeFailure::Tool(format!("no pull request found for {url}")))
    }

    fn pr_info(&self, url: &str) -> Result<PrInfo, ForgeFailure> {
        let state = self.pr_view(url)?;
        let head_ref = self.head_ref(url);
        Ok(PrInfo { state, head_ref })
    }

    fn prs_for_branch(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.enter("list-branch-prs", &format!("{repo_slug}:{branch}"))?;
        Ok(self
            .branch_prs
            .lock()
            .expect("fake forge effects")
            .get(&(repo_slug.to_owned(), branch.to_owned()))
            .cloned()
            .unwrap_or_default())
    }

    fn open_prs_by_base(
        &self,
        repo_slug: &str,
        base_branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.enter("list-base-prs", &format!("{repo_slug}:{base_branch}"))?;
        Ok(self
            .base_prs
            .lock()
            .expect("fake forge effects")
            .get(&(repo_slug.to_owned(), base_branch.to_owned()))
            .cloned()
            .unwrap_or_default())
    }

    fn branch_protection(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<BranchProtection, ForgeFailure> {
        self.enter("branch-protection", &format!("{repo_slug}:{branch}"))?;
        match self
            .protections
            .lock()
            .expect("fake forge effects")
            .get(&(repo_slug.to_owned(), branch.to_owned()))
            .cloned()
        {
            Some(res) => res,
            None => Ok(BranchProtection::default()),
        }
    }

    fn repo_prs(&self, repo_slug: &str) -> Option<Result<RepoPrBatch, ForgeFailure>> {
        let batch = self
            .repo_batches
            .lock()
            .expect("fake forge effects")
            .get(repo_slug)
            .cloned()?;
        Some(self.enter("list-repo-prs", repo_slug).map(|()| batch))
    }

    fn pr_close(&self, url: &str) -> Result<(), ForgeFailure> {
        self.enter("close", url)?;
        let mut states = self.states.lock().expect("fake forge effects");
        match states.get(url) {
            Some(PrState::Open) => {
                states.insert(url.to_owned(), PrState::Closed);
                Ok(())
            }
            Some(_) => Ok(()),
            None => Err(ForgeFailure::Tool(format!(
                "no pull request found for {url}"
            ))),
        }
    }
}

/// One call an [`ExecHost`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCall {
    /// [`ExecHost::mark`].
    Mark(PhaseMarker),
    /// [`ExecHost::capture_started`].
    CaptureStarted {
        /// The area ID.
        area_id: String,
        /// The item path.
        item_path: PathBuf,
    },
    /// [`ExecHost::reverify`].
    Reverify,
    /// [`ExecHost::checkpoint`].
    Checkpoint(Checkpoint),
}

/// An [`ExecHost`] that records every call, refuses the markers it is told
/// to, and answers `reverify` and `interrupted` as scripted.
#[derive(Debug, Default)]
pub struct RecordingHost {
    calls: Mutex<Vec<HostCall>>,
    refuse: Mutex<BTreeSet<String>>,
    reverify: Mutex<Option<TypeCheck>>,
    interrupted: Mutex<Option<ErrorCode>>,
    interrupt_at: Mutex<Option<Checkpoint>>,
}

impl RecordingHost {
    /// Accepts everything; `reverify` passes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Make committing `marker` fail.
    pub fn refuse(&self, marker: PhaseMarker) -> &Self {
        self.refuse
            .lock()
            .expect("recording host")
            .insert(format!("{marker:?}"));
        self
    }

    /// Make `capture_started` fail.
    pub fn refuse_capture_started(&self) -> &Self {
        self.refuse
            .lock()
            .expect("recording host")
            .insert("CaptureStarted".to_owned());
        self
    }

    /// What `reverify` returns.
    pub fn reverify_with(&self, check: TypeCheck) -> &Self {
        *self.reverify.lock().expect("recording host") = Some(check);
        self
    }

    /// Report a signal from now on.
    pub fn interrupt(&self, code: ErrorCode) -> &Self {
        *self.interrupted.lock().expect("recording host") = Some(code);
        self
    }

    /// Report SIGINT once the run reaches `at`.
    pub fn interrupt_at(&self, at: Checkpoint) -> &Self {
        *self.interrupt_at.lock().expect("recording host") = Some(at);
        self
    }

    /// Every call, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<HostCall> {
        self.calls.lock().expect("recording host").clone()
    }

    fn push(&self, c: HostCall) {
        self.calls.lock().expect("recording host").push(c);
    }

    fn refused(&self, what: &str) -> Result<(), BrotError> {
        if self.refuse.lock().expect("recording host").contains(what) {
            Err(BrotError::new(
                ErrorCode::Io,
                format!("{what}: commit failed"),
            ))
        } else {
            Ok(())
        }
    }
}

impl ExecHost for RecordingHost {
    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        self.push(HostCall::Mark(marker));
        self.refused(&format!("{marker:?}"))
    }

    fn capture_started(&self, area_id: &str, item_path: &Path) -> Result<(), BrotError> {
        self.push(HostCall::CaptureStarted {
            area_id: area_id.to_owned(),
            item_path: item_path.to_path_buf(),
        });
        self.refused("CaptureStarted")
    }

    fn reverify(&self) -> Result<TypeCheck, BrotError> {
        self.push(HostCall::Reverify);
        Ok(self
            .reverify
            .lock()
            .expect("recording host")
            .clone()
            .unwrap_or_default())
    }

    fn interrupted(&self) -> Option<ErrorCode> {
        *self.interrupted.lock().expect("recording host")
    }

    fn checkpoint(&self, at: Checkpoint) {
        self.push(HostCall::Checkpoint(at));
        if *self.interrupt_at.lock().expect("recording host") == Some(at) {
            *self.interrupted.lock().expect("recording host") = Some(ErrorCode::Interrupted);
        }
    }
}

type Action = Box<dyn Fn() + Send + Sync>;

/// A [`CheckpointPort`] that records every point reached and runs a
/// closure at the points it is given.
#[derive(Default)]
pub struct FakeCheckpoints {
    reached: Mutex<Vec<Checkpoint>>,
    actions: Mutex<Vec<(Checkpoint, Action)>>,
}

impl std::fmt::Debug for FakeCheckpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCheckpoints")
            .field("reached", &self.reached())
            .finish_non_exhaustive()
    }
}

impl FakeCheckpoints {
    /// Records only.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Run `f` each time the run reaches `at`.
    pub fn at(&self, at: Checkpoint, f: impl Fn() + Send + Sync + 'static) -> &Self {
        self.actions
            .lock()
            .expect("fake checkpoints")
            .push((at, Box::new(f)));
        self
    }

    /// The points reached, in order.
    #[must_use]
    pub fn reached(&self) -> Vec<Checkpoint> {
        self.reached.lock().expect("fake checkpoints").clone()
    }
}

impl CheckpointPort for FakeCheckpoints {
    fn reach(&self, at: Checkpoint) {
        self.reached.lock().expect("fake checkpoints").push(at);
        for (point, f) in self.actions.lock().expect("fake checkpoints").iter() {
            if *point == at {
                f();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ObjectId;

    #[test]
    fn locks_exclude_and_release_on_drop() {
        let l = FakeLocks::new();
        let a = LockName::Object(ObjectId(1));
        let g = l.try_lock(a, LockMode::Exclusive).unwrap();
        assert!(g.is_some() && l.held(a));
        assert!(l.try_lock(a, LockMode::Exclusive).unwrap().is_none());
        assert!(l.try_lock(a, LockMode::Shared).unwrap().is_none());
        drop(g);
        assert!(!l.held(a));
        let s1 = l.try_lock(LockName::Areas, LockMode::Shared).unwrap();
        let s2 = l.try_lock(LockName::Areas, LockMode::Shared).unwrap();
        assert!(s1.is_some() && s2.is_some());
        assert!(
            l.try_lock(LockName::Areas, LockMode::Exclusive)
                .unwrap()
                .is_none()
        );
        drop((s1, s2));
        l.held_elsewhere(a);
        assert!(l.try_lock(a, LockMode::Exclusive).unwrap().is_none());
    }

    #[test]
    fn deferrals_count_and_end_on_drop() {
        let s = FakeSignals::new();
        let d = s.defer();
        assert_eq!(s.deferrals(), 1);
        drop(d);
        assert_eq!(s.deferrals(), 0);
        s.raise(ErrorCode::Terminated);
        assert_eq!(s.pending(), Some(ErrorCode::Terminated));
    }

    #[test]
    fn tokens_are_32_hex_digits_and_distinct() {
        let t = FixedTokens::new();
        let (a, b) = (t.token(), t.token());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }
}
