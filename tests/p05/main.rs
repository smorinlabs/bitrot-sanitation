//! Consolidated P05 integration test binary (clean, quarantine, mount, git, crash).

#[path = "../support/p05.rs"]
mod p05_support;
#[path = "../support/mod.rs"]
mod support;
#[path = "../worktree_support/mod.rs"]
mod wts;

mod backup_refs;
mod clean_branch;
mod clean_claims;
mod clean_dry_run;
mod clean_env;
#[cfg(unix)]
mod clean_guards;
#[cfg(unix)]
mod clean_links;
mod clean_locks;
mod clean_mounts;
#[cfg(target_os = "linux")]
mod clean_mounts_linux;
#[cfg(unix)]
mod clean_output;
#[cfg(unix)]
mod clean_paste;
mod clean_pipeline;
mod clean_policy;
mod clean_remote_branch;
mod clean_replan_real;
#[cfg(unix)]
mod clean_sanity;
mod clean_soft_delete_modes;
mod clean_worktree;
mod clean_worktree_removal;
mod contract_real_git;
mod contract_real_path;
mod doctor_assume_lost;
mod doctor_recovery;
mod fs_contract;
mod git_run;
mod l2_clean_plan;
mod l3_read_only_maintain_init;
mod p05_crash;
mod p05_e2e;
mod p05_network;
mod p05_status_table;
mod p05_two_process;
mod p05_writes;
mod p29_auto_purge;
#[cfg(unix)]
mod p30_branch_pr_merge;
#[cfg(unix)]
mod p31_remote_branch_cleanup;
#[cfg(unix)]
mod p36_status_sweep;
#[cfg(unix)]
mod p41_stateful_ignored;
mod quarantine;
mod quarantine_parallel;
mod quarantine_volumes;
mod reconcile;

#[cfg(unix)]
mod preserve_local;
