//! P04-TS03: recognizer table tests for every FR-OBJ-9 rule, the
//! FR-OBJ-9a file rules, and property tests for the scanner.

use std::io;
use std::path::{Path, PathBuf};

use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;
use crate::config::{CloudRecognizer, Layer, LayerTable};
use crate::error::ErrorCode;
use crate::fakes::{FakeFs, FakeGit, FakeRepo};
use crate::ports::{FileId, FileKind, FsPort, GitPort, Ports};
use crate::types::builtin_registry;

const CWD: &str = "/r/demo";
const HOME: &str = "/home/u";

fn show(c: &Candidate) -> String {
    let mut s = format!("{} {}:{}", c.rule.as_str(), c.type_key, c.raw.input);
    match &c.raw.cwd {
        Some(p) => s.push_str(&format!(" cwd={}", p.display())),
        None => s.push_str(" cwd=-"),
    }
    if let Some(r) = &c.raw.repo {
        s.push_str(&format!(" repo={}", r.display()));
    }
    s
}

fn call(command: &str) -> CommandCall<'_> {
    CommandCall {
        command,
        cwd: Some(Path::new(CWD)),
        stdout: None,
        failed: false,
        home: Some(Path::new(HOME)),
        git_env: false,
    }
}

fn run_call(c: &CommandCall<'_>) -> Vec<String> {
    recognize_command(c, &[])
        .candidates
        .iter()
        .map(show)
        .collect()
}

fn run(command: &str) -> Vec<String> {
    run_call(&call(command))
}

fn check_rows(rows: &[(&str, &[&str])]) {
    let mut failures = Vec::new();
    for (cmd, want) in rows {
        let got = run(cmd);
        if got != *want {
            failures.push(format!("{cmd:?}\n   want {want:?}\n    got {got:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} rows failed:\n{}",
        failures.len(),
        rows.len(),
        failures.join("\n")
    );
}

fn check_none(cmds: &[&str]) {
    let rows: Vec<(&str, &[&str])> = cmds.iter().map(|c| (*c, &[][..])).collect();
    check_rows(&rows);
}

// ---------------------------------------------------------------- worktree

const WT_X: &str = "git-worktree-add worktree:../x cwd=/r/demo";

#[test]
fn git_worktree_add_registers_the_worktree_and_a_dash_b_branch() {
    check_rows(&[
        (
            "git worktree add wt/x-fix -b x-fix",
            &[
                "git-worktree-add worktree:wt/x-fix cwd=/r/demo",
                "git-worktree-add-branch branch:refs/heads/x-fix cwd=/r/demo repo=/r/demo/wt/x-fix",
            ],
        ),
        (
            "git worktree add -b x-fix wt/x-fix",
            &[
                "git-worktree-add worktree:wt/x-fix cwd=/r/demo",
                "git-worktree-add-branch branch:refs/heads/x-fix cwd=/r/demo repo=/r/demo/wt/x-fix",
            ],
        ),
        (
            "git worktree add -bfoo ../x",
            &[
                WT_X,
                "git-worktree-add-branch branch:refs/heads/foo cwd=/r/demo repo=/r/demo/../x",
            ],
        ),
        (
            "git worktree add --track -b fix ../x origin/fix",
            &[
                WT_X,
                "git-worktree-add-branch branch:refs/heads/fix cwd=/r/demo repo=/r/demo/../x",
            ],
        ),
        (
            "git worktree add /abs/wt -b y",
            &[
                "git-worktree-add worktree:/abs/wt cwd=/r/demo",
                "git-worktree-add-branch branch:refs/heads/y cwd=/r/demo repo=/abs/wt",
            ],
        ),
        (
            "git worktree add \"my dir/x\" -b \"y\"",
            &[
                "git-worktree-add worktree:my dir/x cwd=/r/demo",
                "git-worktree-add-branch branch:refs/heads/y cwd=/r/demo repo=/r/demo/my dir/x",
            ],
        ),
    ]);
}

#[test]
fn git_worktree_add_without_dash_b_registers_only_the_worktree() {
    check_rows(&[
        ("git worktree add ../x", &[WT_X]),
        ("git worktree add --detach ../x HEAD~1", &[WT_X]),
        ("git worktree add -d ../x", &[WT_X]),
        ("git worktree add ../x main", &[WT_X]),
        // -B may reset an existing branch:refs/heads/ not provably new.
        ("git worktree add -B x-fix ../x", &[WT_X]),
        (
            "git worktree add -f --lock --reason \"keep me\" ../x",
            &[WT_X],
        ),
        ("git worktree add --reason=why -q ../x", &[WT_X]),
        (
            "git worktree add --no-checkout --guess-remote ../x",
            &[WT_X],
        ),
        (
            "git worktree add -- -weird",
            &["git-worktree-add worktree:-weird cwd=/r/demo"],
        ),
        (
            "git worktree add 'a b'",
            &["git-worktree-add worktree:a b cwd=/r/demo"],
        ),
        (
            "git worktree add my\\ dir",
            &["git-worktree-add worktree:my dir cwd=/r/demo"],
        ),
        (
            "git worktree add ~/wt/x",
            &["git-worktree-add worktree:/home/u/wt/x cwd=/r/demo"],
        ),
    ]);
}

#[test]
fn git_worktree_forms_that_create_nothing() {
    check_none(&[
        "git worktree list",
        "git worktree remove ../x",
        "git worktree prune",
        "git worktree add",
        "git worktree add -b x",
        "git worktree add --orphan -b x ../x",
        "git worktree add ../x main extra",
        "git worktree add --bogus ../x",
        "git worktree add --reason",
        "git worktree add ~user/x",
    ]);
}

// ---------------------------------------------------------------- global git options

#[test]
fn global_git_options_before_the_subcommand() {
    check_rows(&[
        (
            "git -C /r/other worktree add ../x",
            &["git-worktree-add worktree:../x cwd=/r/other"],
        ),
        (
            "git -C sub worktree add x",
            &["git-worktree-add worktree:x cwd=/r/demo/sub"],
        ),
        (
            "git -C /a -C b branch n",
            &["git-branch branch:refs/heads/n cwd=/a/b"],
        ),
        (
            "git -C '' branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo"],
        ),
        ("git -c user.name=x --no-pager worktree add ../x", &[WT_X]),
        (
            "git --no-optional-locks -P --literal-pathspecs branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo"],
        ),
        (
            "git --config-env=core.x=Y branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo"],
        ),
    ]);
}

#[test]
fn global_git_options_that_move_the_repository_register_nothing() {
    check_none(&[
        "git --git-dir=/x/.git branch y",
        "git --git-dir /x/.git branch y",
        "git --work-tree=/x worktree add ../y",
        "git --bare branch y",
        "git --namespace=n branch y",
        "git --unknown branch y",
        "git -C",
        "git -c",
        "GIT_DIR=/x/.git git branch y",
        "GIT_WORK_TREE=/x git branch y",
        "GIT_COMMON_DIR=/x git branch y",
        "export GIT_DIR=/x/.git && git branch y",
        "GIT_DIR=/x/.git; git branch y",
    ]);
}

// ---------------------------------------------------------------- git branch

const BR_NEW: &str = "git-branch branch:refs/heads/new cwd=/r/demo";

#[test]
fn git_branch_creates_a_branch() {
    check_rows(&[
        ("git branch new", &[BR_NEW]),
        ("git branch new main", &[BR_NEW]),
        ("git branch --track new origin/main", &[BR_NEW]),
        ("git branch --track=inherit new origin/main", &[BR_NEW]),
        ("git branch -t new origin/main", &[BR_NEW]),
        ("git branch --no-track new main", &[BR_NEW]),
        ("git branch -q new", &[BR_NEW]),
        ("git branch --create-reflog new", &[BR_NEW]),
        ("git branch -- new", &[BR_NEW]),
        ("git branch 'new'", &[BR_NEW]),
    ]);
}

#[test]
fn git_branch_forms_that_create_nothing() {
    check_none(&[
        "git branch",
        "git branch -d x",
        "git branch -D x",
        "git branch --delete x",
        "git branch -m a b",
        "git branch -M a b",
        "git branch --move a b",
        "git branch -c a b",
        "git branch -C a b",
        "git branch --copy a b",
        "git branch -f x",
        "git branch --force x main",
        "git branch --list",
        "git branch --list 'f*'",
        "git branch -l",
        "git branch -a",
        "git branch -r",
        "git branch --all",
        "git branch --show-current",
        "git branch -v",
        "git branch -vv",
        "git branch --contains HEAD",
        "git branch --merged",
        "git branch --no-merged main",
        "git branch --points-at HEAD",
        "git branch --sort=-committerdate",
        "git branch -u origin/x",
        "git branch --set-upstream-to=origin/x",
        "git branch --unset-upstream",
        "git branch --edit-description",
        "git branch a b c",
        "git branch -qd x",
    ]);
}

// ---------------------------------------------------------------- checkout / switch

const CO: &str = "git-checkout-b branch:refs/heads/feat cwd=/r/demo";
const SW: &str = "git-switch-c branch:refs/heads/feat cwd=/r/demo";

#[test]
fn git_checkout_dash_b_and_switch_dash_c_create_a_branch() {
    check_rows(&[
        ("git checkout -b feat", &[CO]),
        ("git checkout -b feat origin/main", &[CO]),
        ("git checkout -bfeat", &[CO]),
        ("git checkout -q -b feat --track origin/feat", &[CO]),
        ("git checkout --no-track -b feat main", &[CO]),
        ("git switch -c feat", &[SW]),
        ("git switch -c feat main", &[SW]),
        ("git switch -cfeat", &[SW]),
        ("git switch --create feat", &[SW]),
        ("git switch --create=feat main", &[SW]),
        ("git switch -c feat --track origin/feat", &[SW]),
        ("git switch --no-guess -c feat", &[SW]),
    ]);
}

#[test]
fn git_checkout_and_switch_forms_that_create_nothing() {
    check_none(&[
        "git checkout main",
        "git checkout -",
        "git checkout -B feat",
        "git checkout -B feat main",
        "git checkout --orphan feat",
        "git checkout --detach",
        "git checkout -b",
        "git checkout -- file",
        "git checkout -b feat -- file",
        "git checkout -b feat a b",
        "git checkout -qB feat",
        "git checkout -b a -b b",
        "git switch main",
        "git switch -C feat",
        "git switch --force-create feat",
        "git switch --orphan feat",
        "git switch -d HEAD",
        "git switch --detach HEAD",
        "git switch -c",
        "git switch --create",
    ]);
}

// ---------------------------------------------------------------- chains and cd

#[test]
fn chained_commands_are_each_recognized() {
    check_rows(&[
        (
            "git fetch && git worktree add ../x -b y && cd ../x",
            &[
                WT_X,
                "git-worktree-add-branch branch:refs/heads/y cwd=/r/demo repo=/r/demo/../x",
            ],
        ),
        (
            "git branch a; git branch b",
            &[
                "git-branch branch:refs/heads/a cwd=/r/demo",
                "git-branch branch:refs/heads/b cwd=/r/demo",
            ],
        ),
        (
            "git branch a;git branch b",
            &[
                "git-branch branch:refs/heads/a cwd=/r/demo",
                "git-branch branch:refs/heads/b cwd=/r/demo",
            ],
        ),
        (
            "git branch a&&git branch b",
            &[
                "git-branch branch:refs/heads/a cwd=/r/demo",
                "git-branch branch:refs/heads/b cwd=/r/demo",
            ],
        ),
        (
            "git branch a\ngit branch b",
            &[
                "git-branch branch:refs/heads/a cwd=/r/demo",
                "git-branch branch:refs/heads/b cwd=/r/demo",
            ],
        ),
        (
            "git branch a | cat",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
        (
            "git branch a &",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
        (
            "git branch a & git branch b",
            &[
                "git-branch branch:refs/heads/a cwd=/r/demo",
                "git-branch branch:refs/heads/b cwd=/r/demo",
            ],
        ),
        (
            "git branch a;",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
        (
            "git commit -m 'a && git branch fake' && git branch real",
            &["git-branch branch:refs/heads/real cwd=/r/demo"],
        ),
        (
            "git branch 'a;b'",
            &["git-branch branch:refs/heads/a;b cwd=/r/demo"],
        ),
    ]);
}

#[test]
fn a_cd_in_an_and_chain_moves_the_directory_for_the_rest_of_it() {
    check_rows(&[
        (
            "cd /r/other && git worktree add ../x -b y",
            &[
                "git-worktree-add worktree:../x cwd=/r/other",
                "git-worktree-add-branch branch:refs/heads/y cwd=/r/other repo=/r/other/../x",
            ],
        ),
        (
            "cd sub && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/sub"],
        ),
        (
            "cd .. && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r"],
        ),
        (
            "cd ./a/../b && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/b"],
        ),
        (
            "cd ~/c/x && git branch n",
            &["git-branch branch:refs/heads/n cwd=/home/u/c/x"],
        ),
        (
            "cd && git branch n",
            &["git-branch branch:refs/heads/n cwd=/home/u"],
        ),
        (
            "cd -- sub && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/sub"],
        ),
        (
            "cd -P sub && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/sub"],
        ),
        (
            "pushd sub && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/sub"],
        ),
        (
            "true && cd sub && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/sub"],
        ),
        (
            "cd 'my dir' && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/my dir"],
        ),
        (
            "cd sub && git branch a; git branch b",
            &["git-branch branch:refs/heads/a cwd=/r/demo/sub"],
        ),
        (
            "cd a && cd b && git branch n",
            &["git-branch branch:refs/heads/n cwd=/r/demo/a/b"],
        ),
        (
            "git branch a && cd sub",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
    ]);
}

/// With `||` in a list, exit 0 does not prove that any one command in it
/// ran and succeeded, so the list registers nothing.
#[test]
fn a_list_with_an_or_registers_nothing() {
    check_none(&[
        "git status || git branch a",
        "cd sub && git branch n || echo failed",
        "git checkout -b main || git checkout main",
        "git worktree add /abs/x || true",
        "git worktree add sub || true",
        "git -C /abs branch y || exit 1",
    ]);
    assert!(
        gh(
            "gh pr create --fill || gh pr view --json url -q .url",
            Some(PR_URL)
        )
        .is_empty()
    );
    let mut c = call("gcloud run deploy a || true");
    c.failed = false;
    assert!(recognize_command(&c, &gcloud()).cloud.is_empty());
    // Other lists on the line still count.
    assert_eq!(
        run("git status || true; git branch a"),
        ["git-branch branch:refs/heads/a cwd=/r/demo"]
    );
}

/// After a keyword, `{`, or a function definition, later lines may be a
/// body that never ran: nothing more on the line registers.
#[test]
fn nothing_registers_after_a_compound_command_starts() {
    check_none(&[
        "if [ -d /abs/x ]; then\necho ok\nelse\ngit worktree add /abs/x -b y\nfi",
        "f() {\ngit worktree add /abs/x\n}",
        "f () {\ngit worktree add /abs/x\n}",
        "{ true; }; git worktree add /abs/x",
        "while false; do git -C /abs branch y; done",
        "for d in a; do\ngit worktree add /abs/$d\ndone",
        "case x in\n*) git worktree add /abs/x;;\nesac",
        "! git branch x",
        "$GIT branch x; git -C /abs branch y",
    ]);
    // Commands before the compound command still count.
    assert_eq!(
        run("git branch a; if true; then git branch b; fi"),
        ["git-branch branch:refs/heads/a cwd=/r/demo"]
    );
}

#[test]
fn an_unknown_directory_still_allows_absolute_worktree_paths() {
    check_rows(&[
        (
            "cd $D && git worktree add /abs/x -b y",
            &[
                "git-worktree-add worktree:/abs/x cwd=-",
                "git-worktree-add-branch branch:refs/heads/y cwd=- repo=/abs/x",
            ],
        ),
        (
            "cd sub; git worktree add /abs/x",
            &["git-worktree-add worktree:/abs/x cwd=-"],
        ),
    ]);
}

#[test]
fn a_cd_whose_effect_is_uncertain_makes_the_directory_unknown() {
    check_none(&[
        "cd sub; git branch n",
        "cd sub\ngit branch n",
        "cd sub || exit 1 && git branch n",
        "false || cd sub && git branch n",
        "cd sub || true; git branch n",
        "cd sub | cat && git branch n",
        "echo | cd sub && git branch n",
        "cd sub & git branch n",
        "cd - && git branch n",
        "cd $D && git branch n",
        "cd \"$D\" && git branch n",
        "cd a b && git branch n",
        "cd -x sub && git branch n",
        "popd && git branch n",
        "pushd && git branch n",
        "source env.sh && git branch n",
        ". env.sh && git branch n",
        "eval cd sub && git branch n",
        "builtin cd sub && git branch n",
        "command cd sub && git branch n",
        "{ cd sub; git branch n; }",
        "if true; then git branch n; fi",
        "(cd sub && git branch n)",
        "(cd sub) && git branch n",
        "cd ~user && git branch n",
    ]);
}

#[test]
fn without_a_home_directory_tilde_and_bare_cd_are_unresolvable() {
    let mut c = call("cd && git branch n");
    c.home = None;
    assert!(run_call(&c).is_empty());
    let mut c = call("git worktree add ~/x");
    c.home = None;
    assert!(run_call(&c).is_empty());
    // A quoted tilde is a literal name.
    let mut c = call("git worktree add '~/x'");
    c.home = None;
    assert_eq!(run_call(&c), ["git-worktree-add worktree:~/x cwd=/r/demo"]);
}

#[test]
fn without_a_starting_directory_relative_paths_register_nothing() {
    let mut c = call("git branch n; git worktree add ../x; git worktree add /abs/y");
    c.cwd = None;
    assert_eq!(run_call(&c), ["git-worktree-add worktree:/abs/y cwd=-"]);
    let mut c = call("cd /r/o && git branch n");
    c.cwd = None;
    assert_eq!(run_call(&c), ["git-branch branch:refs/heads/n cwd=/r/o"]);
}

// ---------------------------------------------------------------- shell syntax

#[test]
fn redirections_are_not_arguments_or_separators() {
    check_rows(&[
        ("git worktree add ../x >/dev/null 2>&1", &[WT_X]),
        ("git worktree add ../x > out.log", &[WT_X]),
        ("git worktree add ../x>out.log", &[WT_X]),
        ("git worktree add ../x &> log", &[WT_X]),
        ("git worktree add ../x &>>log", &[WT_X]),
        ("git worktree add ../x 2>/dev/null", &[WT_X]),
        ("git worktree add ../x 2> /dev/null", &[WT_X]),
        ("git worktree add ../x >| f", &[WT_X]),
        ("git worktree add ../x < /dev/null", &[WT_X]),
        ("git worktree add ../x <<< hi", &[WT_X]),
        ("git worktree add ../x |& cat", &[WT_X]),
        ("git worktree add ../x 2>&1 | tee log", &[WT_X]),
        ("git worktree add ../x >&2", &[WT_X]),
    ]);
}

#[test]
fn comments_continuations_and_heredocs() {
    check_rows(&[
        (
            "git branch a # make a branch",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
        (
            "git branch a#b",
            &["git-branch branch:refs/heads/a#b cwd=/r/demo"],
        ),
        ("git worktree add \\\n ../x", &[WT_X]),
        (
            "cat <<EOF > f\ngit branch x\nEOF\ngit branch y",
            &["git-branch branch:refs/heads/y cwd=/r/demo"],
        ),
        (
            "cat <<-'EOF'\n\tgit branch x\n\tEOF\ngit branch y",
            &["git-branch branch:refs/heads/y cwd=/r/demo"],
        ),
        (
            "git commit -m \"$(cat <<'EOF'\nIt's done (really\nEOF\n)\" && git branch y",
            &["git-branch branch:refs/heads/y cwd=/r/demo"],
        ),
    ]);
    check_none(&[
        "# git branch a",
        "cat <<EOF\ngit branch x\nEOF",
        "cat <<EOF\ngit branch x",
    ]);
}

#[test]
fn environment_prefixes_are_skipped() {
    check_rows(&[
        (
            "FOO=1 git branch x",
            &["git-branch branch:refs/heads/x cwd=/r/demo"],
        ),
        (
            "A=1 B='two words' git branch x",
            &["git-branch branch:refs/heads/x cwd=/r/demo"],
        ),
        (
            "FOO=$BAR git branch x",
            &["git-branch branch:refs/heads/x cwd=/r/demo"],
        ),
        ("BROT_SESSION=opencode:ses_1 git worktree add ../x", &[WT_X]),
        (
            "FOO=1; git branch x",
            &["git-branch branch:refs/heads/x cwd=/r/demo"],
        ),
    ]);
}

#[test]
fn wrappers_and_other_spellings_of_git_register_nothing() {
    check_none(&[
        "sudo git branch x",
        "env git branch x",
        "env FOO=1 git branch x",
        "command git branch x",
        "exec git branch x",
        "nohup git branch x",
        "time git branch x",
        "/usr/bin/git branch x",
        "bash -c 'git branch x'",
        "sh -c \"git branch x\"",
        "xargs git branch < names",
        "eval git branch x",
    ]);
}

#[test]
fn expansions_and_subshells_register_nothing() {
    check_none(&[
        "(git branch x)",
        "git branch $(whoami)",
        "git branch \"$(whoami)\"",
        "git branch $NAME",
        "git branch \"$NAME\"",
        "git branch ${NAME}",
        "git branch `whoami`",
        "git branch \"`whoami`\"",
        "git worktree add ../x-*",
        "git branch x?",
        "git branch x[1]",
        "git branch {a,b}",
        "git branch 'ok' $X",
        "git branch x <(echo)",
        "$'git' branch x",
        "$GIT branch x",
        "g$X branch x",
        "git $SUB x",
    ]);
}

#[test]
fn malformed_commands_register_nothing() {
    check_none(&[
        "git branch \"x",
        "git branch 'x",
        "git branch x )",
        "git branch x &&",
        "&& git branch x",
        "git branch x | ",
        "git branch x ;;",
        "git branch x ; ; git branch y",
        "git branch $(x",
        "git branch `x",
        "git branch x >",
        "git branch x \\",
        "",
        "   ",
    ]);
}

// ---------------------------------------------------------------- exit status

#[test]
fn a_failed_command_registers_nothing() {
    let mut c = call("git branch a; git worktree add /abs/x; gh pr create");
    c.stdout = Some("https://github.com/o/x/pull/1");
    assert_eq!(run_call(&c).len(), 3);
    c.failed = true;
    assert!(run_call(&c).is_empty());
    assert!(recognize_command(&c, &gcloud()).cloud.is_empty());
}

// ---------------------------------------------------------------- gh pr create

const PR_URL: &str = "https://github.com/o/x/pull/12";

fn gh(command: &str, stdout: Option<&str>) -> Vec<String> {
    let mut c = call(command);
    c.stdout = stdout;
    run_call(&c)
}

#[test]
fn gh_pr_create_takes_the_url_from_stdout() {
    let want = [format!("gh-pr-create pr:{PR_URL} cwd=/r/demo")];
    assert_eq!(
        gh(
            "gh pr create --title t --body b",
            Some(&format!("{PR_URL}\n"))
        ),
        want
    );
    assert_eq!(
        gh(
            "gh pr create --fill",
            Some(&format!(
                "\nCreating pull request for x into main in o/x\n\n{PR_URL}\n"
            ))
        ),
        want
    );
    assert_eq!(
        gh(
            "git push -u origin HEAD && gh pr create --fill",
            Some(PR_URL)
        ),
        want
    );
    assert_eq!(
        gh("gh pr create --body \"$(cat body.md)\"", Some(PR_URL)),
        want
    );
    assert_eq!(
        gh(
            "gh pr create --body \"$(cat <<'EOF'\nIt's (done\nEOF\n)\"",
            Some(PR_URL)
        ),
        want
    );
    // The same URL printed twice is one PR.
    assert_eq!(
        gh(
            "gh pr create --fill",
            Some(&format!("{PR_URL}\n{PR_URL}\n"))
        ),
        want
    );
    // Canonical comparison; the raw input is the line as printed.
    assert_eq!(
        gh("gh pr create", Some("https://GitHub.com/o/x/pull/12/\n")),
        ["gh-pr-create pr:https://GitHub.com/o/x/pull/12/ cwd=/r/demo"]
    );
}

#[test]
fn gh_pr_create_never_guesses_a_url() {
    let two = format!("{PR_URL}\nhttps://github.com/o/x/pull/13\n");
    for (cmd, stdout) in [
        ("gh pr create", None),
        ("gh pr create", Some("")),
        ("gh pr create", Some("no url here\n")),
        (
            "gh pr create",
            Some("see https://github.com/o/x/pull/12 for details"),
        ),
        ("gh pr create --web", Some(PR_URL)),
        ("gh pr create -w", Some(PR_URL)),
        ("gh pr create --dry-run", Some(PR_URL)),
        ("gh pr create; gh pr create", Some(PR_URL)),
        ("gh pr create && gh pr view 13", Some(two.as_str())),
        ("gh pr list", Some(PR_URL)),
        ("gh pr view 12", Some(PR_URL)),
        ("echo https://github.com/o/x/pull/12", Some(PR_URL)),
        ("gh $X create", Some(PR_URL)),
        ("sudo gh pr create", Some(PR_URL)),
        ("gh pr create", Some("https://github.com/o/x/issues/12")),
    ] {
        assert!(gh(cmd, stdout).is_empty(), "{cmd:?} with {stdout:?}");
    }
    let mut c = call("gh pr create");
    c.stdout = Some(PR_URL);
    c.failed = true;
    assert!(run_call(&c).is_empty());
}

// ---------------------------------------------------------------- cloud patterns

fn gcloud() -> Vec<CloudRecognizer> {
    vec![CloudRecognizer {
        pattern: vec!["gcloud".into(), "run".into(), "deploy".into()],
        type_: "run.service".into(),
    }]
}

fn cloud(command: &str) -> Vec<Vec<String>> {
    recognize_command(&call(command), &gcloud())
        .cloud
        .into_iter()
        .map(|m| {
            assert_eq!(m.resource_type, "run.service");
            assert_eq!(m.pattern, ["gcloud", "run", "deploy"]);
            m.argv
        })
        .collect()
}

#[test]
fn cloud_patterns_match_an_argv_prefix() {
    assert_eq!(
        cloud("gcloud run deploy api --region us-central1"),
        [["gcloud", "run", "deploy", "api", "--region", "us-central1"]]
    );
    assert_eq!(cloud("gcloud run deploy"), [["gcloud", "run", "deploy"]]);
    assert_eq!(
        cloud("FOO=1 gcloud \"run\" deploy api"),
        [["gcloud", "run", "deploy", "api"]]
    );
    assert_eq!(
        cloud("cd x && gcloud run deploy a; gcloud run deploy b"),
        [
            ["gcloud", "run", "deploy", "a"],
            ["gcloud", "run", "deploy", "b"]
        ]
    );
    // The whole argv is reported, so all of it must be static.
    assert_eq!(cloud("gcloud run deploy \"$SVC\"").len(), 0);
    for none in [
        "gcloud run services list",
        "gcloud run",
        "gcloud $X deploy",
        "sudo gcloud run deploy api",
        "echo gcloud run deploy",
    ] {
        assert!(cloud(none).is_empty(), "{none:?}");
    }
    let mut c = call("gcloud run deploy api");
    c.failed = true;
    assert!(recognize_command(&c, &gcloud()).cloud.is_empty());
    // None built in (design §10.3).
    assert!(
        recognize_command(&call("gcloud run deploy api"), &[])
            .cloud
            .is_empty()
    );
    // A cloud match is never a candidate.
    assert!(
        recognize_command(&call("gcloud run deploy api"), &gcloud())
            .candidates
            .is_empty()
    );
}

fn cfg(layer: Layer, table: Value) -> Result<crate::config::Config, crate::BrotError> {
    crate::rules::resolve_config(&[LayerTable {
        layer,
        origin: "/f/brot_config.toml".into(),
        table,
    }])
}

#[test]
fn recognize_cloud_is_set_only_from_user_and_system_files() {
    let t = json!({ "recognize": { "cloud": [{ "pattern": ["gcloud", "run", "deploy"], "type": "run.service" }] } });
    assert_eq!(
        cfg(Layer::User, t.clone()).unwrap().recognize.cloud,
        gcloud()
    );
    assert_eq!(
        cfg(Layer::System, t.clone()).unwrap().recognize.cloud,
        gcloud()
    );
    let e = cfg(Layer::Project, t).unwrap_err();
    assert_eq!(e.code, ErrorCode::ConfigInvalid);
    assert!(e.message.contains("recognize.cloud"), "{}", e.message);
    assert!(e.message.contains("project"), "{}", e.message);
    // A project file may still add file exclusions.
    let c = cfg(
        Layer::Project,
        json!({ "recognize": { "file-exclude-prefixes": ["/x"] } }),
    )
    .unwrap();
    assert_eq!(c.recognize.file_exclude_prefixes, ["/x"]);
}

#[test]
fn recognize_cloud_entries_are_validated() {
    for bad in [
        json!([{ "pattern": ["gcloud", ""], "type": "run.service" }]),
        json!([{ "pattern": ["gcloud"], "type": "" }]),
        json!([{ "pattern": [], "type": "t" }]),
        json!([{ "pattern": ["gcloud"] }]),
        json!([{ "type": "t" }]),
        json!([{ "pattern": ["gcloud"], "type": "t", "extra": 1 }]),
        json!(["gcloud"]),
        json!({ "pattern": ["gcloud"], "type": "t" }),
    ] {
        let e = cfg(
            Layer::User,
            json!({ "recognize": { "cloud": bad.clone() } }),
        )
        .expect_err(&bad.to_string());
        assert_eq!(e.code, ErrorCode::ConfigInvalid, "{bad}");
    }
}

// ---------------------------------------------------------------- file writes

#[test]
fn file_writes_register_only_reported_creates() {
    let cwd = Some(Path::new(CWD));
    let w = |p: &str, cwd, ch| recognize_file_write(Path::new(p), cwd, ch);
    let c = w("/tmp/x/notes.txt", cwd, Change::Created).unwrap();
    assert_eq!(show(&c), "file-write file:/tmp/x/notes.txt cwd=/r/demo");
    let c = w("notes.txt", cwd, Change::Created).unwrap();
    assert_eq!(show(&c), "file-write file:notes.txt cwd=/r/demo");
    let c = w("/abs/n.txt", None, Change::Created).unwrap();
    assert_eq!(show(&c), "file-write file:/abs/n.txt cwd=-");
    // A relative path with no known base: no guessing.
    assert_eq!(w("notes.txt", None, Change::Created), None);
    assert_eq!(w("", cwd, Change::Created), None);
    assert_eq!(w("/tmp/n", cwd, Change::Modified), None);
    assert_eq!(w("/tmp/n", cwd, Change::Unknown), None);
}

#[test]
fn origin_is_event_colon_rule() {
    assert_eq!(
        origin("post-tool-use", Rule::GitWorktreeAdd),
        "post-tool-use:git-worktree-add"
    );
    assert_eq!(
        origin("tool-after", Rule::FileWrite),
        "tool-after:file-write"
    );
    let all = [
        Rule::GitWorktreeAdd,
        Rule::GitWorktreeAddBranch,
        Rule::GitBranch,
        Rule::GitCheckoutB,
        Rule::GitSwitchC,
        Rule::GhPrCreate,
        Rule::FileWrite,
        Rule::Cloud,
    ];
    let names: std::collections::BTreeSet<_> = all.iter().map(|r| r.as_str()).collect();
    assert_eq!(names.len(), all.len());
}

// ---------------------------------------------------------------- captured fixtures

fn fixture(rel: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/hooks")
        .join(rel);
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

fn fixture_shell(command: &str, cwd: &str, failed: bool) -> Vec<String> {
    let c = CommandCall {
        command,
        cwd: Some(Path::new(cwd)),
        stdout: None,
        failed,
        home: None,
        git_env: false,
    };
    run_call(&c)
}

#[test]
fn captured_shell_payloads_are_recognized() {
    let want = [
        "git-worktree-add worktree:wt/x-fix cwd=/Users/USER/src/demo",
        "git-worktree-add-branch branch:refs/heads/x-fix cwd=/Users/USER/src/demo repo=/Users/USER/src/demo/wt/x-fix",
    ];
    let cc = fixture("claude-code/PostToolUse.bash-worktree.json");
    let got = fixture_shell(
        cc["tool_input"]["command"].as_str().unwrap(),
        cc["cwd"].as_str().unwrap(),
        false,
    );
    assert_eq!(got, want);

    let muse = fixture("muse/PostToolUse.bash-worktree.json");
    let resp: Value = serde_json::from_str(muse["tool_response"].as_str().unwrap()).unwrap();
    let got = fixture_shell(
        muse["tool_input"]["command"].as_str().unwrap(),
        muse["tool_input"]["workdir"].as_str().unwrap(),
        resp["exit_code"].as_i64() != Some(0),
    );
    assert_eq!(got, want);

    let oc = fixture("opencode/tool.execute.after.shell-worktree.json");
    let got = fixture_shell(
        oc["input"]["command"].as_str().unwrap(),
        oc["input"]["workdir"].as_str().unwrap(),
        oc["result"]["output"]["exitCode"].as_i64() != Some(0),
    );
    assert_eq!(got, want);

    // OpenCode reports a failed command as `status: "completed"`; the exit
    // code decides.
    let oc = fixture("opencode/tool.execute.after.shell-false.json");
    assert_eq!(oc["status"], "completed");
    let failed = oc["result"]["output"]["exitCode"].as_i64() != Some(0);
    assert!(failed);
    assert!(fixture_shell("git branch x", "/r", failed).is_empty());
}

#[test]
fn captured_claude_code_write_payloads_decide_created() {
    for (rel, want) in [
        ("claude-code/PostToolUse.write-create.json", true),
        ("claude-code/PostToolUse.write-update.json", false),
    ] {
        let p = fixture(rel);
        let created = match p["tool_response"]["type"].as_str() {
            Some("create") => Change::Created,
            Some("update") => Change::Modified,
            _ => Change::Unknown,
        };
        let c = recognize_file_write(
            Path::new(p["tool_input"]["file_path"].as_str().unwrap()),
            p["cwd"].as_str().map(Path::new),
            created,
        );
        assert_eq!(c.is_some(), want, "{rel}");
    }
}

// ---------------------------------------------------------------- step 2: filter

fn world() -> (FakeFs, FakeGit) {
    let fs = FakeFs::new();
    fs.dir("/r/demo/.git")
        .dir("/r/demo/sub")
        .dir("/r/demo/wt/x-fix")
        .file("/r/demo/wt/x-fix/.git")
        .file("/r/demo/notes.txt")
        .dir("/scratch")
        .file("/scratch/out.csv")
        .dir("/home/u/.claude/projects")
        .file("/home/u/.claude/projects/a.jsonl")
        .dir("/home/u/.cache/x")
        .file("/home/u/.cache/x/y")
        .dir("/home/u/Library/Caches/z")
        .file("/home/u/Library/Caches/z/f")
        .dir("/home/u/scratch")
        .file("/home/u/scratch/a")
        .dir("/home/u/docs")
        .file("/home/u/docs/a.md")
        .dir("/private/tmp/claude-501/p/s/scratchpad")
        .file("/private/tmp/claude-501/p/s/scratchpad/f.txt")
        .dir("/private/tmp/other")
        .file("/private/tmp/other/f.txt")
        .dir("/private/tmp/foo")
        .file("/private/tmp/foo/a")
        .symlink("/tmp", "/private/tmp");
    fs.dir("/r/demo/vendor/lib")
        .file("/r/demo/vendor/lib/.git")
        .dir("/r/demo/.git/modules/lib")
        .dir("/r/sep")
        .file("/r/sep/.git")
        .dir("/store/sep.git");
    let git = FakeGit::new();
    // A submodule checkout and a `--separate-git-dir` primary checkout:
    // both hold a `.git` file, and neither is a linked worktree. The
    // submodule is listed first so the fake finds it before `/r/demo`.
    git.repo(FakeRepo {
        common_dir: "/r/demo/.git/modules/lib".into(),
        worktrees: vec!["/r/demo/vendor/lib".into()],
        ..Default::default()
    });
    git.repo(FakeRepo {
        common_dir: "/store/sep.git".into(),
        worktrees: vec!["/r/sep".into()],
        ..Default::default()
    });
    git.repo(FakeRepo {
        common_dir: "/r/demo/.git".into(),
        worktrees: vec!["/r/demo".into(), "/r/demo/wt/x-fix".into()],
        remotes: Default::default(),
        refs: ["refs/heads/main".to_owned(), "refs/heads/x-fix".to_owned()].into(),
    });
    (fs, git)
}

fn filter_in(cands: Vec<Candidate>, configured: &[&str]) -> Filtered {
    let (fs, git) = world();
    let ports = Ports { fs: &fs, git: &git };
    let configured: Vec<String> = configured.iter().map(|s| (*s).to_owned()).collect();
    let ex = Exclusions::new(Some(Path::new(HOME)), &configured);
    filter_candidates(cands, &builtin_registry(), &ports, &ex)
}

fn cand(type_key: &'static str, input: &str, rule: Rule) -> Candidate {
    Candidate {
        type_key,
        raw: RawLocator::new(input, CWD),
        rule,
        custom: None,
        exit_proved: true,
    }
}

fn file(path: &str) -> Candidate {
    recognize_file_write(Path::new(path), Some(Path::new(CWD)), Change::Created).unwrap()
}

fn accepted_keys(f: &Filtered) -> Vec<String> {
    f.accepted.iter().map(|a| a.locator.key.clone()).collect()
}

#[test]
fn recognized_git_objects_are_canonicalized_and_must_exist() {
    let cands = recognize_command(
        &call("git worktree add wt/x-fix -b x-fix && git branch main && git branch nope"),
        &[],
    )
    .candidates;
    let f = filter_in(cands, &[]);
    assert_eq!(
        accepted_keys(&f),
        [
            "worktree:/r/demo/wt/x-fix?repo=/r/demo/.git",
            "branch:/r/demo/.git#refs/heads/x-fix",
            "branch:/r/demo/.git#refs/heads/main",
        ]
    );
    assert_eq!(f.rejected.len(), 1);
    assert_eq!(f.rejected[0].candidate.raw.input, "refs/heads/nope");
    assert!(
        f.rejected[0].reason.contains("refs/heads/nope"),
        "{}",
        f.rejected[0].reason
    );
}

/// `WorktreeType::canonicalize` resolves any path to the work tree that
/// holds it; a recognized worktree must be that root, and linked.
#[test]
fn a_worktree_candidate_must_be_a_linked_worktree_root() {
    let f = filter_in(
        vec![
            cand("worktree", "sub", Rule::GitWorktreeAdd),
            cand("worktree", ".", Rule::GitWorktreeAdd),
            cand("worktree", "/r/demo", Rule::GitWorktreeAdd),
            cand("worktree", "wt/x-fix", Rule::GitWorktreeAdd),
            cand("worktree", "wt/x-fix/", Rule::GitWorktreeAdd),
        ],
        &[],
    );
    assert_eq!(
        accepted_keys(&f),
        [
            "worktree:/r/demo/wt/x-fix?repo=/r/demo/.git",
            "worktree:/r/demo/wt/x-fix?repo=/r/demo/.git",
        ]
    );
    let rejected: Vec<&str> = f
        .rejected
        .iter()
        .map(|r| r.candidate.raw.input.as_str())
        .collect();
    assert_eq!(rejected, ["sub", ".", "/r/demo"]);
}

/// Without a home directory the harness exclusions cannot be applied, so
/// no new file is registered.
#[test]
fn files_need_a_known_home_directory() {
    let (fs, git) = world();
    let ports = Ports { fs: &fs, git: &git };
    let ex = Exclusions::new(None, &[]);
    let f = filter_candidates(
        vec![
            file("/scratch/out.csv"),
            cand("pr", PR_URL, Rule::GhPrCreate),
        ],
        &builtin_registry(),
        &ports,
        &ex,
    );
    assert_eq!(accepted_keys(&f), [format!("pr:{PR_URL}")]);
    assert!(
        f.rejected[0].reason.contains("home"),
        "{}",
        f.rejected[0].reason
    );
}

#[test]
fn one_rejection_never_drops_another_and_order_is_kept() {
    let f = filter_in(
        vec![
            cand("worktree", "wt/missing", Rule::GitWorktreeAdd),
            cand(
                "pr",
                "https://GITHUB.com/o/x/pull/12/files",
                Rule::GhPrCreate,
            ),
            cand("pr", "not a url", Rule::GhPrCreate),
            file("/scratch/out.csv"),
        ],
        &[],
    );
    assert_eq!(
        accepted_keys(&f),
        ["pr:https://github.com/o/x/pull/12", "file:/scratch/out.csv"]
    );
    let rejected: Vec<&str> = f
        .rejected
        .iter()
        .map(|r| r.candidate.raw.input.as_str())
        .collect();
    assert_eq!(rejected, ["wt/missing", "not a url"]);
    assert!(f.rejected.iter().all(|r| !r.reason.is_empty()));
}

#[test]
fn new_files_inside_a_work_tree_or_an_excluded_prefix_are_dropped() {
    let f = filter_in(
        vec![
            file("/scratch/out.csv"),
            file("notes.txt"),
            file("/r/demo/sub/new.txt"),
            file("/home/u/.claude/projects/a.jsonl"),
            file("/home/u/.cache/x/y"),
            file("/home/u/Library/Caches/z/f"),
            file("/tmp/claude-501/p/s/scratchpad/f.txt"),
            file("/private/tmp/claude-501/p/s/scratchpad/f.txt"),
            file("/tmp/other/f.txt"),
            file("/home/u/docs/a.md"),
            file("/home/u/scratch/a"),
            file("/tmp/foo/a"),
        ],
        &["~/scratch", "/tmp/foo", "relative/ignored"],
    );
    assert_eq!(
        accepted_keys(&f),
        [
            "file:/scratch/out.csv",
            "file:/private/tmp/other/f.txt",
            "file:/home/u/docs/a.md",
        ]
    );
    let why: Vec<(&str, &str)> = f
        .rejected
        .iter()
        .map(|r| (r.candidate.raw.input.as_str(), r.reason.as_str()))
        .collect();
    for (input, reason) in &why {
        let expect = if input.starts_with("/r/demo") || *input == "notes.txt" {
            "work tree"
        } else {
            "excluded"
        };
        assert!(reason.contains(expect), "{input}: {reason}");
    }
    assert_eq!(why.len(), 9);
}

#[test]
fn the_default_exclusion_list() {
    let ex = Exclusions::new(Some(Path::new(HOME)), &[]);
    let got: Vec<String> = ex
        .prefixes()
        .iter()
        .map(|p| p.display().to_string())
        .collect();
    for want in [
        "/home/u/.borg1",
        "/home/u/.claude",
        "/home/u/.codex",
        "/home/u/.config/opencode",
        "/home/u/.dsh",
        "/home/u/.gemini",
        "/home/u/.local/share/muse",
        "/home/u/.local/share/opencode",
        "/home/u/.local/state/opencode",
        "/home/u/.opencode",
        "/home/u/.pi",
        "/home/u/.cache",
        "/home/u/Library/Caches",
    ] {
        assert!(got.iter().any(|g| g == want), "{want} missing from {got:?}");
    }
    let ex = Exclusions::new(None, &["~/x".to_owned(), "/abs".to_owned()]);
    let got: Vec<&Path> = ex.prefixes().iter().map(PathBuf::as_path).collect();
    assert_eq!(got, [Path::new("/abs")]);
}

/// Ports that panic on any call.
struct NoPorts;

impl FsPort for NoPorts {
    fn realpath(&self, _: &Path) -> io::Result<PathBuf> {
        panic!("realpath called")
    }
    fn lstat(&self, _: &Path) -> io::Result<Option<FileKind>> {
        panic!("lstat called")
    }
    fn file_id(&self, _: &Path) -> io::Result<Option<FileId>> {
        panic!("file_id called")
    }
    fn dir_entries(&self, _: &Path) -> io::Result<Vec<(std::ffi::OsString, u64)>> {
        panic!("dir_entries called")
    }
}

impl GitPort for NoPorts {
    fn common_dir(&self, _: &Path) -> io::Result<PathBuf> {
        panic!("git called")
    }
    fn toplevel(&self, _: &Path) -> io::Result<PathBuf> {
        panic!("git called")
    }
    fn remote_url(&self, _: &Path, _: &str) -> io::Result<String> {
        panic!("git called")
    }
    fn ref_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
        panic!("git called")
    }
    fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
        panic!("git called")
    }
    fn symbolic_ref(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
        panic!("git called")
    }
    fn rev_parse(&self, _: &Path, _: &str) -> io::Result<Option<String>> {
        panic!("git called")
    }
    fn linked_worktrees(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
        panic!("git called")
    }
    fn local_branches(&self, _: &Path) -> io::Result<Vec<String>> {
        panic!("git called")
    }
    fn patches_in_base(&self, _: &Path, _: &str, _: &str) -> io::Result<bool> {
        panic!("git called")
    }
    fn commit_exists(&self, _: &Path, _: &str) -> io::Result<bool> {
        panic!("git called")
    }
    fn first_parent_commits(&self, _: &Path, _: &str, _: &str) -> io::Result<Vec<String>> {
        panic!("git called")
    }
}

#[test]
fn no_candidates_means_no_port_calls() {
    let ports = Ports {
        fs: &NoPorts,
        git: &NoPorts,
    };
    let ex = Exclusions::new(Some(Path::new(HOME)), &[]);
    let f = filter_candidates(Vec::new(), &builtin_registry(), &ports, &ex);
    assert_eq!(f, Filtered::default());
    // A PR needs no port either.
    let f = filter_candidates(
        vec![cand("pr", PR_URL, Rule::GhPrCreate)],
        &builtin_registry(),
        &ports,
        &ex,
    );
    assert_eq!(accepted_keys(&f), [format!("pr:{PR_URL}")]);
}

// ---------------------------------------------------------------- the scanner

/// The scanner's view of a command line: words (`?` marks an unresolvable
/// one), operators between commands, `!` before an opaque command.
fn shape(input: &str) -> Option<String> {
    let script = lex::scan(input)?;
    let mut out = Vec::new();
    for (cmd, op) in &script.commands {
        let mut words: Vec<String> = cmd
            .words
            .iter()
            .map(|w| {
                let mut s = w.text.clone();
                if w.unresolvable {
                    s.push('?');
                }
                s
            })
            .collect();
        if cmd.opaque {
            words.insert(0, "!".into());
        }
        out.push(words.join(" "));
        if let Some(op) = op {
            out.push(
                match op {
                    lex::Op::And => "&&",
                    lex::Op::Or => "||",
                    lex::Op::Pipe => "|",
                    lex::Op::Seq => ";",
                    lex::Op::Background => "&",
                }
                .into(),
            );
        }
    }
    Some(out.join(" "))
}

#[test]
fn the_scanner_splits_on_unquoted_operators_only() {
    let rows: &[(&str, Option<&str>)] = &[
        ("a&&b", Some("a && b")),
        ("a && b || c", Some("a && b || c")),
        ("a;b", Some("a ; b")),
        ("a | b |& c", Some("a | b | c")),
        ("a & b", Some("a & b")),
        ("a &", Some("a &")),
        ("a\nb", Some("a ; b")),
        ("a\n\n b", Some("a ; b")),
        ("\"a&&b\" 'c;d' e\\;f", Some("a&&b c;d e;f")),
        ("a 2>&1 >/dev/null", Some("a")),
        ("a &>x b", Some("a b")),
        ("a 3< in", Some("a")),
        ("x=1 a", Some("x=1 a")),
        ("a $b \"c$d\" 'e$f'", Some("a $b? c$d? e$f")),
        ("a $(b; c) d", Some("a $(b; c)? d")),
        ("(a; b) c", Some("! c")),
        ("a ~/x '~/y' b~", Some("a ~/x ~/y b~")),
        ("a # c && d", Some("a")),
        ("a \\\nb", Some("a b")),
        ("a \"b", None),
        ("a )", None),
        ("&& a", None),
        ("a &&", None),
        ("a ;;", None),
    ];
    let mut failures = Vec::new();
    for (input, want) in rows {
        let got = shape(input);
        if got.as_deref() != *want {
            failures.push(format!("{input:?}: want {want:?}, got {got:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn shellish() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just("git".to_owned()),
            Just("worktree".to_owned()),
            Just("add".to_owned()),
            Just("branch".to_owned()),
            Just("-b".to_owned()),
            Just("cd".to_owned()),
            "[ a-z/.~'\"\\\\$`(){};&|<>#*?=\\n-]{1,4}",
        ],
        0..16,
    )
    .prop_map(|v| v.join(" "))
}

proptest! {
    /// P04-TS03: the scanner and splitter never panic, on any input.
    #[test]
    fn the_scanner_never_panics(s in ".*") {
        let _ = lex::scan(&s);
    }

    #[test]
    fn the_scanner_never_panics_on_shell_syntax(s in shellish()) {
        let _ = lex::scan(&s);
    }

    /// P04-TS03: recognition is deterministic and never panics.
    #[test]
    fn recognition_is_deterministic(
        s in prop_oneof![shellish(), ".*"],
        stdout in proptest::option::of(".*"),
        failed in any::<bool>(),
        cwd in any::<bool>(),
    ) {
        let mut c = call(&s);
        c.stdout = stdout.as_deref();
        c.failed = failed;
        if !cwd {
            c.cwd = None;
        }
        let a = recognize_command(&c, &gcloud());
        let b = recognize_command(&c, &gcloud());
        prop_assert_eq!(a, b);
    }

    /// A branch name round-trips through any quoting.
    #[test]
    fn branch_names_round_trip_through_quoting(name in "[a-z][a-z0-9/_.-]{0,12}") {
        let want = vec![format!("git-branch branch:refs/heads/{name} cwd=/r/demo")];
        prop_assert_eq!(run(&format!("git branch {name}")), want.clone());
        prop_assert_eq!(run(&format!("git branch '{name}'")), want.clone());
        prop_assert_eq!(run(&format!("git branch \"{name}\"")), want.clone());
        prop_assert_eq!(run(&format!("FOO=1 git -C . branch {name} 2>&1 | cat")), vec![
            format!("git-branch branch:refs/heads/{name} cwd=/r/demo/."),
        ]);
    }

    #[test]
    fn file_write_recognition_never_panics(path in ".*", rel in any::<bool>()) {
        let cwd = rel.then(|| Path::new(CWD));
        let _ = recognize_file_write(Path::new(&path), cwd, Change::Created);
    }
}

// ---------------------------------------------------------------- P04 review fixes

/// R1: git always reads these names as short names, so `refs/heads/main`
/// creates `refs/heads/refs/heads/main`, never the existing `main`.
#[test]
fn a_new_branch_name_is_always_a_short_name() {
    check_rows(&[
        (
            "git checkout -b refs/heads/main",
            &["git-checkout-b branch:refs/heads/refs/heads/main cwd=/r/demo"],
        ),
        (
            "git branch refs/heads/main",
            &["git-branch branch:refs/heads/refs/heads/main cwd=/r/demo"],
        ),
        (
            "git switch -c refs/tags/v1",
            &["git-switch-c branch:refs/heads/refs/tags/v1 cwd=/r/demo"],
        ),
        (
            "git worktree add -b refs/heads/main ../x",
            &[
                WT_X,
                "git-worktree-add-branch branch:refs/heads/refs/heads/main cwd=/r/demo repo=/r/demo/../x",
            ],
        ),
    ]);
    // With `main` existing, the candidate is not the main branch.
    let cands = recognize_command(&call("git checkout -b refs/heads/main"), &[]).candidates;
    let f = filter_in(cands, &[]);
    assert!(f.accepted.is_empty(), "{:?}", accepted_keys(&f));
    assert!(
        f.rejected[0].reason.contains("refs/heads/refs/heads/main"),
        "{}",
        f.rejected[0].reason
    );
}

/// R2: a submodule checkout and a `--separate-git-dir` primary checkout
/// hold a `.git` file too; only a linked worktree's git dir lies under
/// `<common>/worktrees/`.
#[test]
fn a_submodule_or_separate_git_dir_checkout_is_not_a_linked_worktree() {
    let f = filter_in(
        vec![
            cand("worktree", "vendor/lib", Rule::GitWorktreeAdd),
            cand("worktree", "/r/sep", Rule::GitWorktreeAdd),
            cand("worktree", "wt/x-fix", Rule::GitWorktreeAdd),
        ],
        &[],
    );
    assert_eq!(
        accepted_keys(&f),
        ["worktree:/r/demo/wt/x-fix?repo=/r/demo/.git"]
    );
    let rejected: Vec<&str> = f
        .rejected
        .iter()
        .map(|r| r.candidate.raw.input.as_str())
        .collect();
    assert_eq!(rejected, ["vendor/lib", "/r/sep"]);
    assert!(
        f.rejected
            .iter()
            .all(|r| r.reason.contains("not a linked worktree")),
        "{:?}",
        f.rejected
    );
}

/// R3: a relative working directory names no fixed place: it is unknown,
/// exactly like no working directory.
#[test]
fn a_relative_working_directory_is_unknown() {
    let mut c = call("git branch foo; git worktree add ../x; git worktree add /abs/y");
    c.cwd = Some(Path::new("proj"));
    assert_eq!(run_call(&c), ["git-worktree-add worktree:/abs/y cwd=-"]);
    let mut c = call("cd /abs && git branch n");
    c.cwd = Some(Path::new("proj"));
    assert_eq!(run_call(&c), ["git-branch branch:refs/heads/n cwd=/abs"]);
    let mut c = call("git -C sub branch n");
    c.cwd = Some(Path::new(""));
    assert!(run_call(&c).is_empty());
    let rel = Some(Path::new("rel"));
    assert_eq!(
        recognize_file_write(Path::new("notes.txt"), rel, Change::Created),
        None
    );
    let c = recognize_file_write(Path::new("/abs/n.txt"), rel, Change::Created).unwrap();
    assert_eq!(show(&c), "file-write file:/abs/n.txt cwd=-");
}

/// R5: the URL must come from a `gh pr create` whose output reaches
/// stdout last and unfiltered, and that created the PR.
#[test]
fn gh_pr_create_registers_only_as_the_last_command() {
    let exists =
        format!("a pull request for branch \"x\" into branch \"main\" already exists:\n{PR_URL}\n");
    for (cmd, stdout) in [
        ("gh pr create --fill 2>&1 | tail -5", exists.as_str()),
        ("gh pr create --fill 2>&1", exists.as_str()),
        ("gh pr create --fill | tail -5", PR_URL),
        ("gh pr create --fill | cat", PR_URL),
        ("gh pr create; echo done", PR_URL),
        ("gh pr create && echo done", PR_URL),
        ("gh pr create\necho done", PR_URL),
        ("gh pr create &", PR_URL),
        (
            "gh pr create --fill && gh pr view --json url -q .url",
            PR_URL,
        ),
    ] {
        assert!(gh(cmd, Some(stdout)).is_empty(), "{cmd:?}");
    }
    let want = [format!("gh-pr-create pr:{PR_URL} cwd=/r/demo")];
    assert_eq!(gh("gh pr create --fill;", Some(PR_URL)), want);
    assert_eq!(gh("gh pr create --fill\n", Some(PR_URL)), want);
    assert_eq!(gh("echo a | gh pr create --fill", Some(PR_URL)), want);
}

fn layers(tables: &[(Layer, Value)]) -> Result<crate::config::Config, crate::BrotError> {
    let ls: Vec<LayerTable> = tables
        .iter()
        .map(|(layer, table)| LayerTable {
            layer: *layer,
            origin: format!("/{}/brot_config.toml", layer.as_str()),
            table: table.clone(),
        })
        .collect();
    crate::rules::resolve_config(&ls)
}

/// R6b: exclusions concatenate across layers, so a project file cannot
/// empty the user's list; an entry that names no fixed place is an error.
#[test]
fn file_exclusions_concatenate_and_are_validated() {
    let ex = |v: Value| json!({ "recognize": { "file-exclude-prefixes": v } });
    let c = layers(&[
        (Layer::System, ex(json!(["/sys"]))),
        (Layer::User, ex(json!(["~/secrets", "~"]))),
        (Layer::Project, ex(json!([]))),
    ])
    .unwrap();
    assert_eq!(
        c.recognize.file_exclude_prefixes,
        ["/sys", "~/secrets", "~"]
    );
    let c = layers(&[
        (Layer::User, ex(json!(["/u"]))),
        (Layer::Project, ex(json!(["/p"]))),
    ])
    .unwrap();
    assert_eq!(c.recognize.file_exclude_prefixes, ["/u", "/p"]);
    for bad in ["$HOME/secrets", "secrets", "~other/x", "", "./x"] {
        for layer in [Layer::User, Layer::Project] {
            let e = layers(&[(layer, ex(json!([bad])))]).expect_err(bad);
            assert_eq!(e.code, ErrorCode::ConfigInvalid, "{bad}");
            assert!(
                e.message.contains("recognize.file-exclude-prefixes"),
                "{}",
                e.message
            );
            assert!(e.message.contains(&format!("'{bad}'")), "{}", e.message);
        }
    }
}

/// R7: commands the shell does not run register nothing.
#[test]
fn text_the_shell_does_not_run_registers_nothing() {
    check_none(&[
        // (a) `$"…"` is a (translated) double-quoted string.
        "echo $\"; git branch main #\"",
        // (b) nothing after `exit`, `return` or `logout` runs.
        "echo done; exit 0; git branch main",
        "exit\ngit branch main",
        "return 0; git branch main",
        "logout; git branch main",
        // (c) an unquoted heredoc joins a line ending in `\` with the next,
        // so the body does not end at the first delimiter line.
        "cat <<EOF\nfoo \\\nEOF\ngit branch main\nEOF",
        "x=$(cat <<EOF\nfoo \\\nEOF\ngit branch main\nEOF\n)",
    ]);
    // A command before `exit` still counts, and a quoted delimiter keeps
    // the backslash literal.
    check_rows(&[
        (
            "git branch a && exit 0",
            &["git-branch branch:refs/heads/a cwd=/r/demo"],
        ),
        (
            "cat <<'EOF'\nfoo \\\nEOF\ngit branch b",
            &["git-branch branch:refs/heads/b cwd=/r/demo"],
        ),
        (
            "echo $\"x\" && git branch c",
            &["git-branch branch:refs/heads/c cwd=/r/demo"],
        ),
    ]);
}

/// R8: git redirected by the harness environment registers no git object.
#[test]
fn an_environment_that_redirects_git_registers_no_git_object() {
    let mut c = call("git branch foo; git worktree add /abs/x; gh pr create");
    c.stdout = Some(PR_URL);
    c.git_env = true;
    assert_eq!(
        run_call(&c),
        [format!("gh-pr-create pr:{PR_URL} cwd=/r/demo")]
    );
}

/// R9: directory tracking is linear in the command, and oversized commands
/// are not scanned at all.
#[test]
fn a_long_cd_chain_costs_linear_work() {
    for n in [100usize, 200] {
        let cmd = format!("{}git branch x", "cd a && ".repeat(n));
        let (r, steps) = recognize_counted(&call(&cmd), &[]);
        let dir = format!("/r/demo{}", "/a".repeat(n));
        assert_eq!(r.candidates.len(), 1, "{n}");
        assert_eq!(r.candidates[0].raw.cwd.as_deref(), Some(Path::new(&dir)));
        // One component per `cd a`, not the whole path again each time.
        assert!(steps <= 2 * n, "{n} cds visited {steps} path components");
    }
}

#[test]
fn oversized_commands_are_not_scanned() {
    let pad = |len: usize| format!("git branch x # {}", "a".repeat(len));
    assert_eq!(run(&pad(MAX_COMMAND_BYTES - 64)).len(), 1);
    assert!(run(&pad(MAX_COMMAND_BYTES)).is_empty());
    let many = |n: usize| format!("{}git branch x", "true; ".repeat(n - 1));
    assert_eq!(run(&many(MAX_SIMPLE_COMMANDS)).len(), 1);
    assert!(run(&many(MAX_SIMPLE_COMMANDS + 1)).is_empty());
    // A long `cd` chain under the byte cap is past the command cap.
    let cmd = format!("{}git branch x", "cd a && ".repeat(8000));
    assert!(cmd.len() < MAX_COMMAND_BYTES);
    assert!(run(&cmd).is_empty());
}

// ---------------------------------------------------------------- second review

/// N2: an `exit` with a literal non-zero status that ran would have made
/// the line fail, and a failed line registers nothing; so on a line that
/// succeeded it did not run, and recognition goes on.
#[test]
fn a_guard_exit_with_a_non_zero_status_does_not_stop_recognition() {
    check_rows(&[
        (
            "git fetch origin || exit 1\ngit branch t1",
            &["git-branch branch:refs/heads/t1 cwd=/r/demo"],
        ),
        (
            "git fetch -q || exit 1; git worktree add -b t4 /abs/t4-wt",
            &[
                "git-worktree-add worktree:/abs/t4-wt cwd=/r/demo",
                "git-worktree-add-branch branch:refs/heads/t4 cwd=/r/demo repo=/abs/t4-wt",
            ],
        ),
        (
            "test -d x || return 2; git branch t2",
            &["git-branch branch:refs/heads/t2 cwd=/r/demo"],
        ),
    ]);
    check_none(&[
        "echo done; exit 0; git branch main",
        "exit; git branch main",
        "exit 00; git branch main",
        "exit 256; git branch main",
        "exit $CODE; git branch main",
        "exit foo; git branch main",
        "return; git branch main",
        "logout 0; git branch main",
        "true || exit 0; git branch main",
    ]);
}

/// Residual of R5: the URL must be `gh pr create`'s own output.
#[test]
fn gh_pr_create_needs_its_own_url_on_the_last_line() {
    let seven = "https://github.com/o/x/pull/7";
    for (cmd, stdout) in [
        // Its stdout went elsewhere: the URL came from another command.
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill >/dev/null",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill > out",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill >> out",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill &>/dev/null",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill 1>/dev/null",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill >&2",
            seven,
        ),
        (
            "gh pr view 7 --json url -q .url; gh pr create --fill 1>&2",
            seven,
        ),
        // Not on the last non-empty line: something printed after it.
        (
            "gh pr create --fill",
            "https://github.com/o/x/pull/7\ndone\n",
        ),
    ] {
        assert!(gh(cmd, Some(stdout)).is_empty(), "{cmd:?}");
    }
    let want = [format!("gh-pr-create pr:{PR_URL} cwd=/r/demo")];
    assert_eq!(
        gh(
            "git push && gh pr create --fill",
            Some(&format!("{PR_URL}\n\n"))
        ),
        want
    );
    assert_eq!(gh("gh pr create --fill 2>/dev/null", Some(PR_URL)), want);
    assert_eq!(gh("gh pr create --fill 2>&1", Some(PR_URL)), want);
    assert_eq!(gh("gh pr create --fill < body.md", Some(PR_URL)), want);
}

// ---------------------------------------------------------------- P24 raw-delete guard

/// P24-TS01: pure shell raw-delete detector recognizes `rm`/`rmdir`/`unlink`,
/// `git worktree remove`, `git branch -d/-D/--delete`, and `gh pr close`
/// (including chained commands, wrappers, subshells, and `sh -c`), while
/// ignoring safe commands (`ls`, `git status`, `brot object clean`, quoted
/// strings, comments, heredocs, and `command -v`).
#[test]
fn p24_ts01_pure_shell_raw_delete_detector() {
    let detect = |cmd: &str| {
        recognize_deletes(&DeleteCall {
            command: cmd,
            cwd: Some(Path::new("/r/demo")),
            home: Some(Path::new("/Users/s")),
            git_env: false,
        })
    };

    // Safe commands produce zero targets (fast path).
    for safe in [
        "ls -la",
        "git status",
        "git diff --stat",
        "git branch feat",
        "git branch -a",
        "git branch -dr origin/feat",
        "git branch --delete --remotes origin/feat",
        "git worktree add ../wt-x -b x",
        "git worktree list",
        "gh pr view 42",
        "gh pr list",
        "brot object clean obj_1",
        "brot object clean obj_1 --yes --mode hard",
        "echo \"rm -rf /r/demo/tracked\"",
        "printf 'git branch -D feat'",
        "git commit -m \"rm -rf /etc && git branch -D old\"",
        "# rm -rf /r/demo/tracked",
        "cat <<'EOF'\nrm -rf /r/demo/tracked\ngit branch -D feat\nEOF",
        "command -v rm",
        "command -V git",
        "which rm",
        "rm -rf",
    ] {
        assert!(
            detect(safe).is_empty(),
            "safe command should produce no delete targets: {safe:?} -> {:?}",
            detect(safe)
        );
    }

    // `rm`, `rmdir`, `unlink`, recursive flags, relative/tilde/`..`, `--`, wrappers, chains.
    assert_eq!(
        detect("rm report.csv"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/r/demo/report.csv"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: false,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("rm -rf ~/scratch/out/"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/Users/s/scratch/out"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("/bin/rm --recursive --force -- -odd.txt"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/r/demo/-odd.txt"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("sudo -u root env -i FOO=1 command rm -fr ../wt-a"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/r/wt-a"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("cd sub && rm -rf ."),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/r/demo/sub"),
            cwd: Some(PathBuf::from("/r/demo/sub")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("(cd /tmp && unlink f.txt)"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/tmp/f.txt"),
            cwd: Some(PathBuf::from("/tmp")),
            recursive: false,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("if test -d /w/dir; then rm -R /w/dir; fi"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/w/dir"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("false || { rmdir /w/empty; }"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/w/empty"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: false,
            rule: DeleteRule::Rm,
        }]
    );
    assert_eq!(
        detect("bash -lc 'rm -rf /w/tracked'"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/w/tracked"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );
    // Static operand after an unresolvable variable is still caught.
    assert_eq!(
        detect("rm -rf $TMP /w/tracked"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/w/tracked"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Rm,
        }]
    );

    // `git worktree remove`.
    assert_eq!(
        detect("git worktree remove --force ../wt-fix"),
        vec![DeleteTarget::Worktree {
            path: PathBuf::from("/r/wt-fix"),
            cwd: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GitWorktreeRemove,
        }]
    );
    assert_eq!(
        detect("git -C /r/other worktree remove -f wt/x-fix"),
        vec![DeleteTarget::Worktree {
            path: PathBuf::from("/r/other/wt/x-fix"),
            cwd: Some(PathBuf::from("/r/other")),
            rule: crate::recognize::DeleteRule::GitWorktreeRemove,
        }]
    );

    // `git branch -d/-D/--delete` (including combined flags & multiple branches).
    assert_eq!(
        detect("git branch -d feat/one"),
        vec![DeleteTarget::Branch {
            ref_name: "refs/heads/feat/one".to_owned(),
            short_name: "feat/one".to_owned(),
            repo_dir: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GitBranchDelete,
        }]
    );
    assert_eq!(
        detect("git -C /r/other branch -Df b1 b2"),
        vec![
            DeleteTarget::Branch {
                ref_name: "refs/heads/b1".to_owned(),
                short_name: "b1".to_owned(),
                repo_dir: Some(PathBuf::from("/r/other")),
                rule: crate::recognize::DeleteRule::GitBranchDelete,
            },
            DeleteTarget::Branch {
                ref_name: "refs/heads/b2".to_owned(),
                short_name: "b2".to_owned(),
                repo_dir: Some(PathBuf::from("/r/other")),
                rule: crate::recognize::DeleteRule::GitBranchDelete,
            },
        ]
    );
    assert_eq!(
        detect("git --no-pager branch --delete old-branch"),
        vec![DeleteTarget::Branch {
            ref_name: "refs/heads/old-branch".to_owned(),
            short_name: "old-branch".to_owned(),
            repo_dir: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GitBranchDelete,
        }]
    );

    // `gh pr close` (full URL, number with `-R`/`--repo`, bare number with `-c`).
    assert_eq!(
        detect("gh pr close https://github.com/acme/demo/pull/42 --delete-branch"),
        vec![DeleteTarget::Pr {
            url: Some("https://github.com/acme/demo/pull/42".to_owned()),
            number: Some(42),
            repo: None,
            cwd: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GhPrClose,
        }]
    );
    assert_eq!(
        detect("gh pr close '#42' -c 'closing now' -R acme/demo"),
        vec![DeleteTarget::Pr {
            url: None,
            number: Some(42),
            repo: Some("acme/demo".to_owned()),
            cwd: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GhPrClose,
        }]
    );
    assert_eq!(
        detect("gh pr close 99 --repo=github.example.com/acme/demo"),
        vec![DeleteTarget::Pr {
            url: None,
            number: Some(99),
            repo: Some("github.example.com/acme/demo".to_owned()),
            cwd: Some(PathBuf::from("/r/demo")),
            rule: crate::recognize::DeleteRule::GhPrClose,
        }]
    );
}

#[test]
fn new_audit_guard_rules_detect_targets() {
    use crate::recognize::{DeleteCall, DeleteRule, DeleteTarget, recognize_deletes};
    let detect = |cmd: &str| {
        recognize_deletes(&DeleteCall {
            command: cmd,
            cwd: Some(Path::new("/r/demo")),
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        })
    };

    // trash / gio trash / trash-put / mv ... ~/.Trash
    assert_eq!(
        detect("trash /tmp/scratch/foo.txt"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/tmp/scratch/foo.txt"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Trash,
        }]
    );
    assert_eq!(
        detect("mv /tmp/scratch/a.txt ~/.Trash/"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/tmp/scratch/a.txt"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::Trash,
        }]
    );
    // Regular mv to a non-Trash target is not a trash delete.
    assert!(detect("mv /tmp/scratch/a.txt /tmp/scratch/b.txt").is_empty());

    // find -delete
    assert_eq!(
        detect("find /tmp/scratch -name '*.tmp' -delete"),
        vec![DeleteTarget::Path {
            path: PathBuf::from("/tmp/scratch"),
            cwd: Some(PathBuf::from("/r/demo")),
            recursive: true,
            rule: DeleteRule::FindDelete,
        }]
    );
    assert!(detect("find /tmp/scratch -name '*.tmp'").is_empty());

    // git worktree prune (skips --dry-run / -n)
    assert_eq!(
        detect("git worktree prune"),
        vec![DeleteTarget::WorktreePrune {
            repo_dir: Some(PathBuf::from("/r/demo")),
        }]
    );
    assert!(detect("git worktree prune --dry-run").is_empty());
    assert!(detect("git worktree prune -n").is_empty());

    // git push --delete and :branch refspec
    assert_eq!(
        detect("git push origin --delete feat/old"),
        vec![DeleteTarget::RemoteBranch {
            remote: "origin".to_owned(),
            ref_name: "refs/heads/feat/old".to_owned(),
            short_name: "feat/old".to_owned(),
            repo_dir: Some(PathBuf::from("/r/demo")),
        }]
    );
    assert_eq!(
        detect("git push origin :feat/old"),
        vec![DeleteTarget::RemoteBranch {
            remote: "origin".to_owned(),
            ref_name: "refs/heads/feat/old".to_owned(),
            short_name: "feat/old".to_owned(),
            repo_dir: Some(PathBuf::from("/r/demo")),
        }]
    );
    assert!(detect("git push origin --delete --dry-run feat/old").is_empty());

    // gh pr merge --delete-branch / -d
    assert_eq!(
        detect("gh pr merge 42 --squash --delete-branch -R acme/demo"),
        vec![DeleteTarget::Pr {
            url: None,
            number: Some(42),
            repo: Some("acme/demo".to_owned()),
            cwd: Some(PathBuf::from("/r/demo")),
            rule: DeleteRule::GhPrMergeDeleteBranch,
        }]
    );
    assert!(detect("gh pr merge 42 --squash").is_empty());

    // gh api -X DELETE repos/<owner>/<repo>/git/refs/heads/<branch>
    assert_eq!(
        detect("gh api -X DELETE repos/acme/demo/git/refs/heads/feat/old"),
        vec![DeleteTarget::ApiRemoteRef {
            hostname: None,
            owner_repo: "acme/demo".to_owned(),
            ref_name: "refs/heads/feat/old".to_owned(),
            cwd: Some(PathBuf::from("/r/demo")),
        }]
    );
    assert_eq!(
        detect(
            "gh api --hostname ghe.example.com -X DELETE repos/acme/demo/git/refs/heads/feat/old"
        ),
        vec![DeleteTarget::ApiRemoteRef {
            hostname: Some("ghe.example.com".to_owned()),
            owner_repo: "acme/demo".to_owned(),
            ref_name: "refs/heads/feat/old".to_owned(),
            cwd: Some(PathBuf::from("/r/demo")),
        }]
    );
    assert!(detect("gh api repos/acme/demo/git/refs/heads/feat/old").is_empty());

    // find -name '-delete' is a predicate value, NOT the -delete action.
    assert!(detect("find /tmp/tracked -name '-delete'").is_empty());
    assert!(detect("find /tmp/tracked -exec echo -delete \\;").is_empty());
    assert_eq!(detect("find /tmp/tracked -name '*.tmp' -delete").len(), 1);
}

#[test]
fn parse_rules_and_opt_in_capture_rules_respect_config() {
    use crate::config::{ParseConfig, RecognizeConfig};
    use crate::recognize::{CommandCall, Rule, recognize_command_with_config};
    use crate::rules::CaptureRuleAction;

    // 1. parse.* rules enabled by default in RecognizeConfig::default(), disabled when false.
    let on_cfg = RecognizeConfig::default();
    let off_cfg = RecognizeConfig {
        parse: ParseConfig::strict(),
        ..RecognizeConfig::default()
    };

    // abs-bin-path
    let abs_call = CommandCall {
        command: "/usr/bin/git checkout -b feat/abs",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert_eq!(
        recognize_command_with_config(&abs_call, &on_cfg)
            .candidates
            .iter()
            .map(|c| c.rule)
            .collect::<Vec<_>>(),
        vec![Rule::GitCheckoutB]
    );
    assert!(
        recognize_command_with_config(&abs_call, &off_cfg)
            .candidates
            .is_empty()
    );

    // shell-wrapper
    let wrap_call = CommandCall {
        command: "bash -lc 'git worktree add ../wt -b feat/wrapped'",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert_eq!(
        recognize_command_with_config(&wrap_call, &on_cfg)
            .candidates
            .iter()
            .map(|c| c.rule)
            .collect::<Vec<_>>(),
        vec![Rule::GitWorktreeAdd, Rule::GitWorktreeAddBranch]
    );
    assert!(
        recognize_command_with_config(&wrap_call, &off_cfg)
            .candidates
            .is_empty()
    );

    // pr-trailing-hint
    let pr_call = CommandCall {
        command: "gh pr create --title t --body b",
        cwd: Some(Path::new("/r/demo")),
        stdout: Some("https://github.com/acme/demo/pull/42\nhint: Use gh pr view\n"),
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert_eq!(
        recognize_command_with_config(&pr_call, &on_cfg)
            .candidates
            .iter()
            .map(|c| c.rule)
            .collect::<Vec<_>>(),
        vec![Rule::GhPrCreate]
    );
    assert!(
        recognize_command_with_config(&pr_call, &off_cfg)
            .candidates
            .is_empty()
    );

    // multiline-errexit-cd
    let ml_call = CommandCall {
        command: "set -euo pipefail\ncd /r/other\ngit switch -c feat/ml",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    let ml_on = recognize_command_with_config(&ml_call, &on_cfg);
    assert_eq!(ml_on.candidates.len(), 1);
    assert_eq!(ml_on.candidates[0].raw.cwd, Some(PathBuf::from("/r/other")));
    assert!(
        recognize_command_with_config(&ml_call, &off_cfg)
            .candidates
            .is_empty()
    );

    // 2. Opt-in capture rules (off by default, captured when set to "on").
    let mut opt_cfg = RecognizeConfig::default();
    opt_cfg
        .rules
        .insert("git-push-remote-branch".to_owned(), CaptureRuleAction::On);
    opt_cfg
        .rules
        .insert("git-clone".to_owned(), CaptureRuleAction::On);
    opt_cfg
        .rules
        .insert("shell-file-create".to_owned(), CaptureRuleAction::On);

    let push_call = CommandCall {
        command: "git push -u origin feat/remote",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert!(
        recognize_command_with_config(&push_call, &on_cfg)
            .candidates
            .is_empty()
    );
    let push_res = recognize_command_with_config(&push_call, &opt_cfg);
    assert_eq!(push_res.candidates.len(), 1);
    assert_eq!(push_res.candidates[0].rule, Rule::GitPushRemoteBranch);
    assert_eq!(push_res.candidates[0].raw.remote.as_deref(), Some("origin"));

    let clone_call = CommandCall {
        command: "git clone https://github.com/acme/demo.git /tmp/scratch/demo-clone",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert!(
        recognize_command_with_config(&clone_call, &on_cfg)
            .candidates
            .is_empty()
    );
    let clone_res = recognize_command_with_config(&clone_call, &opt_cfg);
    assert_eq!(clone_res.candidates.len(), 1);
    assert_eq!(clone_res.candidates[0].rule, Rule::GitClone);
    assert_eq!(clone_res.candidates[0].type_key, "directory");

    let redir_call = CommandCall {
        command: "echo hello > /tmp/scratch/out.txt",
        cwd: Some(Path::new("/r/demo")),
        stdout: None,
        failed: false,
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };
    assert!(
        recognize_command_with_config(&redir_call, &on_cfg)
            .candidates
            .is_empty()
    );
    let redir_res = recognize_command_with_config(&redir_call, &opt_cfg);
    assert_eq!(redir_res.candidates.len(), 1);
    assert_eq!(redir_res.candidates[0].rule, Rule::ShellFileCreate);
    assert_eq!(redir_res.candidates[0].raw.input, "/tmp/scratch/out.txt");

    // 3. Master recognize.enabled = false suppresses everything.
    opt_cfg.enabled = false;
    assert!(
        recognize_command_with_config(&abs_call, &opt_cfg)
            .candidates
            .is_empty()
    );
    assert!(
        recognize_command_with_config(&push_call, &opt_cfg)
            .candidates
            .is_empty()
    );

    // 4. Review regressions: attached `>`, terminal `/.git` clone, `touch -r`,
    //    conditional `&& cd` under `set -e`, redirected `bash -c` stdout.
    let mut reg_cfg = RecognizeConfig::default();
    reg_cfg
        .rules
        .insert("shell-file-create".to_owned(), CaptureRuleAction::On);
    reg_cfg
        .rules
        .insert("git-clone".to_owned(), CaptureRuleAction::On);

    let attached_redir = recognize_command_with_config(
        &CommandCall {
            command: "echo hi>/tmp/scratch/attached.txt",
            cwd: Some(Path::new("/r/demo")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &reg_cfg,
    );
    assert_eq!(attached_redir.candidates.len(), 1);
    assert_eq!(
        attached_redir.candidates[0].raw.input,
        "/tmp/scratch/attached.txt"
    );

    let dot_git_clone = recognize_command_with_config(
        &CommandCall {
            command: "git clone ../origin/normal/.git",
            cwd: Some(Path::new("/tmp/scratch")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &reg_cfg,
    );
    assert_eq!(dot_git_clone.candidates.len(), 1);
    assert_eq!(dot_git_clone.candidates[0].raw.input, "normal");

    let touch_ref = recognize_command_with_config(
        &CommandCall {
            command: "touch -r /tmp/scratch/ref.txt /tmp/scratch/new.txt",
            cwd: Some(Path::new("/r/demo")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &reg_cfg,
    );
    assert_eq!(touch_ref.candidates.len(), 1);
    assert_eq!(touch_ref.candidates[0].raw.input, "/tmp/scratch/new.txt");

    let cond_cd = recognize_command_with_config(
        &CommandCall {
            command: "set -e; false && cd /r/other; git branch topic",
            cwd: Some(Path::new("/r/demo")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &on_cfg,
    );
    assert!(
        cond_cd.candidates.is_empty(),
        "conditional `&& cd` must not carry cwd into next list: {:?}",
        cond_cd.candidates
    );

    let redir_wrapper = recognize_command_with_config(
        &CommandCall {
            command: "echo https://github.com/acme/demo/pull/1 && bash -c 'gh pr create --title x' > /tmp/out",
            cwd: Some(Path::new("/r/demo")),
            stdout: Some("https://github.com/acme/demo/pull/1\n"),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &on_cfg,
    );
    assert!(
        redir_wrapper.candidates.is_empty(),
        "redirected bash -c wrapper must not receive outer stdout: {:?}",
        redir_wrapper.candidates
    );
}

#[test]
fn pr2_parsers_pr_collapse_wrappers_and_script_delete_guards() {
    use super::delete::{DeleteCall, DeleteRule, recognize_deletes_with_vars};
    use crate::config::{ParseConfig, RecognizeConfig};
    use crate::rules::CaptureRuleAction;

    let def = RecognizeConfig::default();

    // 1. P103: full multiline indented gh 2.105+ hint block + 3-line gh upgrade notice + filter pipe.
    let pr_stdout = "\
https://github.com/acme/web-app/pull/64
hint: if you need to wait for checks to finish, run:
    gh event listen --resource https://github.com/acme/web-app/pull/64
  - press Ctrl+C to stop listening
A new release of gh is available: 2.107.0 → 2.108.0
To upgrade, run: brew upgrade gh
https://github.com/cli/cli/releases/tag/v2.108.0
";
    let pr_pipe = recognize_command_with_config(
        &CommandCall {
            command: "gh pr create --fill 2>&1 | tail -n 1",
            cwd: Some(Path::new("/r/demo")),
            stdout: Some(pr_stdout),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert_eq!(pr_pipe.candidates.len(), 1);
    assert_eq!(pr_pipe.candidates[0].rule, Rule::GhPrCreate);
    assert_eq!(
        pr_pipe.candidates[0].raw.input,
        "https://github.com/acme/web-app/pull/64"
    );

    // Non-read-only pipe or trailing non-hint text must still be rejected.
    let pr_bad_pipe = recognize_command_with_config(
        &CommandCall {
            command: "gh pr create --fill | xargs echo",
            cwd: Some(Path::new("/r/demo")),
            stdout: Some("https://github.com/acme/web-app/pull/64\n"),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert!(pr_bad_pipe.candidates.is_empty());

    // 2. C202: gh api POST repos/<o>/<r>/pulls (JSON and --jq plain text) vs GET/PATCH.
    let api_post = recognize_command_with_config(
        &CommandCall {
            command: "gh api repos/acme/web-app/pulls -f title=hi -f head=feat/a -f base=main",
            cwd: Some(Path::new("/r/demo")),
            stdout: Some(r#"{"number":12,"html_url":"https://github.com/acme/web-app/pull/12"}"#),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert_eq!(api_post.candidates.len(), 1);
    assert_eq!(api_post.candidates[0].rule, Rule::GhApiPrCreate);
    let api_get = recognize_command_with_config(
        &CommandCall {
            command: "gh api repos/acme/web-app/pulls",
            cwd: Some(Path::new("/r/demo")),
            stdout: Some(r#"{"html_url":"https://github.com/acme/web-app/pull/12"}"#),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert!(api_get.candidates.is_empty());

    // 3. P104 set -o errexit / set +o errexit with seq_cd = false.
    let mut errexit_only = RecognizeConfig::default();
    errexit_only.parse.seq_cd = false;
    let on_res = recognize_command_with_config(
        &CommandCall {
            command: "set -o errexit\ncd /r/demo\ngit branch feat/eo",
            cwd: Some(Path::new("/Users/dev")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &errexit_only,
    );
    assert_eq!(on_res.candidates.len(), 1);
    let cleared_res = recognize_command_with_config(
        &CommandCall {
            command: "set -o errexit\nset +o errexit\ncd /r/demo\ngit branch feat/eo-off",
            cwd: Some(Path::new("/Users/dev")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &errexit_only,
    );
    assert!(cleared_res.candidates.is_empty());

    // 4. P105 dynamic reassignment invalidates prior static literal.
    let inv = recognize_command_with_config(
        &CommandCall {
            command: "WT=/tmp/ok\nWT=$(mktemp -d)\ngit -C /r/demo worktree add \"$WT\" main",
            cwd: Some(Path::new("/Users/dev")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert!(inv.candidates.is_empty());

    // 5. P107 env -C and GIT_DIR exclusion + clustered flags (`-qb`) + dynamic start-point.
    let wrapped = recognize_command_with_config(
        &CommandCall {
            command: "( true ) && env -C /r/demo git worktree add --detach /tmp/wt-1 \"$BASE\"",
            cwd: Some(Path::new("/Users/dev")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert_eq!(wrapped.candidates.len(), 1);
    assert_eq!(wrapped.candidates[0].rule, Rule::GitWorktreeAdd);
    let git_dir_env = recognize_command_with_config(
        &CommandCall {
            command: "env GIT_DIR=/other/.git git branch feat/nope",
            cwd: Some(Path::new("/r/demo")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &def,
    );
    assert!(git_dir_env.candidates.is_empty());

    // 6. C107 gh repo clone + C302 mktemp -d when opted in.
    let mut opt = RecognizeConfig {
        parse: ParseConfig::default(),
        ..RecognizeConfig::default()
    };
    opt.rules
        .insert("git-clone".to_owned(), CaptureRuleAction::On);
    opt.rules
        .insert("shell-file-create".to_owned(), CaptureRuleAction::On);
    let gh_clone = recognize_command_with_config(
        &CommandCall {
            command: "gh repo clone acme/cli-kit /tmp/ck -- --depth 1",
            cwd: Some(Path::new("/Users/dev")),
            stdout: None,
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &opt,
    );
    assert_eq!(gh_clone.candidates.len(), 1);
    assert_eq!(gh_clone.candidates[0].rule, Rule::GitClone);
    let mkd = recognize_command_with_config(
        &CommandCall {
            command: "mktemp -d /tmp/stage.XXXXXX",
            cwd: Some(Path::new("/Users/dev")),
            stdout: Some("/tmp/stage.a1b2c3\n"),
            failed: false,
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        &opt,
    );
    assert_eq!(mkd.candidates.len(), 1);
    assert_eq!(mkd.candidates[0].type_key, "directory");
    assert_eq!(mkd.candidates[0].rule, Rule::ShellFileCreate);

    // 7. G305 script-delete: deduped shutil.rmtree, Path var binding, Node fs.rmSync, and string-literal false positives.
    let py_var = recognize_deletes_with_vars(
        &DeleteCall {
            command: "python3 -c 'from pathlib import Path; p = Path(\"/tmp/a.txt\"); p.unlink()'",
            cwd: Some(Path::new("/Users/dev")),
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        true,
    );
    assert_eq!(py_var.len(), 1);
    assert_eq!(py_var[0].rule(), DeleteRule::ScriptDelete);

    let py_heredoc = recognize_deletes_with_vars(
        &DeleteCall {
            command: "python3 - <<'PY'\nimport shutil\nshutil.rmtree('/tmp/wt')\nPY",
            cwd: Some(Path::new("/Users/dev")),
            home: Some(Path::new("/Users/dev")),
            git_env: false,
        },
        true,
    );
    assert_eq!(
        py_heredoc.len(),
        1,
        "must not duplicate shutil.rmtree vs rmtree"
    );
    assert_eq!(py_heredoc[0].rule(), DeleteRule::ScriptDelete);

    // Quoted deletion syntax inside print(...) must NOT trigger false positives!
    for benign in [
        "python3 -c 'print(\"shutil.rmtree(\\\"/tmp/a\\\")\")'",
        "python3 -c \"print('os.remove(\\\"/tmp/a\\\")')\"",
        "node -e 'console.log(\"fs.rmSync(\\\"/tmp/a\\\")\")'",
    ] {
        let hits = recognize_deletes_with_vars(
            &DeleteCall {
                command: benign,
                cwd: Some(Path::new("/Users/dev")),
                home: Some(Path::new("/Users/dev")),
                git_env: false,
            },
            true,
        );
        assert!(hits.is_empty(), "false positive on {benign}: {hits:?}");
    }
}

#[test]
fn pr2_filter_excludes_scratchpad_clone_repos_but_keeps_real_repo_worktrees_in_scratchpads() {
    use super::filter::{Exclusions, filter_candidates};

    let fs = FakeFs::new();
    let git = FakeGit::new();

    // 1. Disposable clone repo inside OpenCode's `$TMPDIR/opencode` scratchpad.
    let oc_repo = PathBuf::from("/private/var/folders/aa/bb/T/opencode/clone");
    let oc_git = oc_repo.join(".git");
    fs.dir(&oc_repo).dir(&oc_git);
    git.repo(FakeRepo {
        common_dir: oc_git,
        worktrees: vec![oc_repo.clone()],
        remotes: Default::default(),
        refs: ["refs/heads/feat/temp".to_owned()].into(),
    });

    // 2. Real-repo linked worktree whose checkout directory happens to live under `/tmp/claude-501/...`
    //    while its `common_dir` is the real `/Users/dev/src/app/.git`!
    let real_repo = PathBuf::from("/Users/dev/src/app");
    let real_git = real_repo.join(".git");
    let wt_in_scratch = PathBuf::from("/tmp/claude-501/task/wt-real");
    let wt_admin = real_git.join("worktrees/wt-real");
    fs.dir(&real_repo)
        .dir(&real_git)
        .dir(&wt_in_scratch)
        .file(wt_in_scratch.join(".git"))
        .dir(&wt_admin);
    git.repo(FakeRepo {
        common_dir: real_git,
        worktrees: vec![real_repo.clone(), wt_in_scratch.clone()],
        remotes: Default::default(),
        refs: ["refs/heads/main".to_owned()].into(),
    });

    let ports = Ports { fs: &fs, git: &git };
    let excl = Exclusions::new(Some(Path::new("/Users/dev")), &[]);
    let out = filter_candidates(
        vec![
            Candidate {
                type_key: "branch",
                raw: RawLocator::with_cwd("refs/heads/feat/temp", Some(oc_repo)),
                rule: Rule::GitBranch,
                custom: None,
                exit_proved: true,
            },
            Candidate {
                type_key: "worktree",
                raw: RawLocator::with_cwd(
                    wt_in_scratch.to_string_lossy().into_owned(),
                    Some(real_repo),
                ),
                rule: Rule::GitWorktreeAdd,
                custom: None,
                exit_proved: true,
            },
        ],
        &builtin_registry(),
        &ports,
        &excl,
    );
    assert_eq!(out.accepted.len(), 1);
    assert_eq!(out.accepted[0].candidate.type_key, "worktree");
    assert_eq!(out.rejected.len(), 1);
}

#[test]
fn close_recognizer_handles_plain_gh_pr_merge_skips_auto_and_evaluates_custom_close_rules() {
    use crate::config::{Layer, LayerTable};
    use crate::rules::resolve_config;
    use serde_json::json;

    let cfg = resolve_config(&[LayerTable {
        layer: Layer::User,
        origin: "test".to_owned(),
        table: json!({
            "close": {
                "custom-rules": [
                    {
                        "name": "limactl-delete",
                        "code": "UX101",
                        "argv-prefix": ["limactl", "delete"],
                        "exclude-any-flag": ["--dry-run"],
                        "object-type": "custom",
                        "subtype": "lima-vm",
                        "locator-from": "last-arg"
                    },
                    {
                        "name": "wt-drop",
                        "code": "UX102",
                        "argv-prefix": ["wt", "drop"],
                        "require-any-flag": ["--yes"],
                        "object-type": "worktree",
                        "locator-from": "flag:--path"
                    }
                ]
            }
        }),
    }])
    .unwrap();

    let call = |cmd: &'static str| DeleteCall {
        command: cmd,
        cwd: Some(Path::new("/Users/dev/src/web-app")),
        home: Some(Path::new("/Users/dev")),
        git_env: false,
    };

    // Plain `gh pr merge 42 --squash` matches close (`X202`) but NOT pre-tool guard.
    let plain_guard = recognize_deletes_with_config(&call("gh pr merge 42 --squash"), &cfg);
    assert!(plain_guard.is_empty(), "plain merge must not trigger guard");
    let plain_close = recognize_closes_with_config(&call("gh pr merge 42 --squash"), &cfg);
    assert_eq!(plain_close.len(), 1);
    assert_eq!(plain_close[0].rule(), DeleteRule::GhPrMerge);
    assert_eq!(plain_close[0].rule().close_code(), "X202");

    // `gh pr merge 42 --delete-branch` matches BOTH guard (`G202`) and close (`X202`).
    let del_guard = recognize_deletes_with_config(&call("gh pr merge 42 --delete-branch"), &cfg);
    assert_eq!(del_guard.len(), 1);
    assert_eq!(del_guard[0].rule(), DeleteRule::GhPrMergeDeleteBranch);
    let del_close = recognize_closes_with_config(&call("gh pr merge 42 --delete-branch"), &cfg);
    assert_eq!(del_close.len(), 1);
    assert_eq!(del_close[0].rule().close_code(), "X202");

    // `--auto` and `--disable-auto` queue toggles match NEITHER.
    assert!(recognize_closes_with_config(&call("gh pr merge 42 --auto --squash"), &cfg).is_empty());
    assert!(recognize_closes_with_config(&call("gh pr merge 42 --disable-auto"), &cfg).is_empty());

    // Custom close rules (`UX101`, `UX102`).
    let custom_hits = recognize_closes_with_config(
        &call("limactl delete sandbox-01 && wt drop --yes --path /tmp/wt-a"),
        &cfg,
    );
    assert_eq!(custom_hits.len(), 2);
    match &custom_hits[0] {
        DeleteTarget::CustomClose {
            rule_code,
            object_type,
            subtype,
            locator,
            ..
        } => {
            assert_eq!(rule_code, "UX101");
            assert_eq!(object_type, "custom");
            assert_eq!(subtype.as_deref(), Some("lima-vm"));
            assert_eq!(locator, "sandbox-01");
        }
        other => panic!("expected CustomClose, got {other:?}"),
    }
    match &custom_hits[1] {
        DeleteTarget::CustomClose {
            rule_code,
            object_type,
            locator,
            ..
        } => {
            assert_eq!(rule_code, "UX102");
            assert_eq!(object_type, "worktree");
            assert_eq!(locator, "/tmp/wt-a");
        }
        other => panic!("expected CustomClose, got {other:?}"),
    }
    // Excluded/missing-flag commands do not fire.
    assert!(
        recognize_closes_with_config(&call("limactl delete --dry-run sandbox-01"), &cfg).is_empty()
    );
    assert!(recognize_closes_with_config(&call("wt drop --path /tmp/wt-a"), &cfg).is_empty());
}

/// P36-T06: pure recognizer verification of `Candidate::exit_proved` across
/// single commands, `&&`-only chains, masking lists (`;`, newline, `|`, `|&`,
/// `&`), nested `sh -c`, exit-hijacking prefixes (`trap`, `exec`, `source`,
/// `.`, `eval`, `builtin`, `alias`, unstripped `command`), and `git worktree
/// add` mutually-exclusive flag conflicts (`-b`/`-B`/`-d`).
#[test]
fn p36_t06_exit_proved_and_worktree_flag_conflicts() {
    let default_cfg = RecognizeConfig::default();
    let strict_cfg = RecognizeConfig {
        parse: ParseConfig::strict(),
        ..RecognizeConfig::default()
    };
    let flags = |cmd: &str, cfg: &RecognizeConfig| -> Vec<(Rule, bool)> {
        recognize_command_with_config(&call(cmd), cfg)
            .candidates
            .into_iter()
            .map(|c| (c.rule, c.exit_proved))
            .collect()
    };

    // Proved: single commands, trailing `;`/newline, `&&`-only chains, final list after harmless prefix.
    for (cmd, want) in [
        ("git branch feat", vec![(Rule::GitBranch, true)]),
        ("git branch feat;", vec![(Rule::GitBranch, true)]),
        ("git branch feat\n", vec![(Rule::GitBranch, true)]),
        ("git branch feat && echo ok", vec![(Rule::GitBranch, true)]),
        (
            "git branch a && git branch b",
            vec![(Rule::GitBranch, true), (Rule::GitBranch, true)],
        ),
        (
            "cd /r/demo && git checkout -b feat && echo ok",
            vec![(Rule::GitCheckoutB, true)],
        ),
        (
            "cd /r/demo\ngit switch -c feat",
            vec![(Rule::GitSwitchC, true)],
        ),
        (
            "git worktree add -bdev ../wt && echo ok",
            vec![
                (Rule::GitWorktreeAdd, true),
                (Rule::GitWorktreeAddBranch, true),
            ],
        ),
        (
            "git fetch | tail -n 5 && git checkout -b feat",
            vec![(Rule::GitCheckoutB, true)],
        ),
        (
            "bash -c 'git branch feat && echo ok'",
            vec![(Rule::GitBranch, true)],
        ),
    ] {
        assert_eq!(flags(cmd, &default_cfg), want, "cmd={cmd}");
    }

    // Masked: non-last sequential lists, pipes, background `&`, nested wrapper masking, exit-hijack prefixes.
    for (cmd, want) in [
        ("git branch existing; true", vec![(Rule::GitBranch, false)]),
        ("git branch existing\ntrue", vec![(Rule::GitBranch, false)]),
        (
            "git branch existing && echo ok; true",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "git branch existing; git branch fresh",
            vec![(Rule::GitBranch, false), (Rule::GitBranch, true)],
        ),
        ("git branch existing | cat", vec![(Rule::GitBranch, false)]),
        ("git branch existing |& cat", vec![(Rule::GitBranch, false)]),
        (
            "git branch existing | cat && echo ok",
            vec![(Rule::GitBranch, false)],
        ),
        ("git branch existing &", vec![(Rule::GitBranch, false)]),
        (
            "git branch existing && echo ok &",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "git checkout -b existing; true",
            vec![(Rule::GitCheckoutB, false)],
        ),
        (
            "git switch -c existing; true",
            vec![(Rule::GitSwitchC, false)],
        ),
        (
            "git worktree add -b existing ../wt; true",
            vec![
                (Rule::GitWorktreeAdd, false),
                (Rule::GitWorktreeAddBranch, false),
            ],
        ),
        (
            "bash -c 'git branch existing; true'",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "bash -c 'git branch existing'; true",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "bash -c 'git branch existing' | cat",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "trap 'exit 0' EXIT; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "trap 'exit 0' EXIT && git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "false || trap 'exit 0' EXIT; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "command trap 'exit 0' EXIT; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "exec true; git -C /r/demo branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "source f.sh; git -C /r/demo branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            ". f.sh; git -C /r/demo branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "eval 'exit 0'; git -C /r/demo branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "builtin exit 0; git -C /r/demo branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "alias git=true; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "set -e; git branch existing && echo ok; true",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "set -n; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "set -en; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "set -o noexec; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        (
            "set -eo noexec; git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
        ("set -e; git branch fresh", vec![(Rule::GitBranch, true)]),
        (
            "set -euo pipefail; git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        ("set -- -n; git branch fresh", vec![(Rule::GitBranch, true)]),
        ("set - -n; git branch fresh", vec![(Rule::GitBranch, true)]),
        ("env -uS git branch fresh", vec![(Rule::GitBranch, true)]),
        (
            "sudo -k git -C /r/demo branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo --reset-timestamp git -C /r/demo branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -uvagrant git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -kuvagrant git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -ku vagrant git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -gwheel git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -D/var/lib git branch fresh",
            vec![(Rule::GitBranch, true)],
        ),
        (
            "sudo -b git branch existing",
            vec![(Rule::GitBranch, false)],
        ),
    ] {
        assert_eq!(flags(cmd, &default_cfg), want, "cmd={cmd}");
    }

    // Strict mode (without `cmd_wrappers`): unstripped `command` also marks exit untrusted.
    assert_eq!(
        flags(
            "command exec true; git -C /r/demo branch existing",
            &strict_cfg
        ),
        vec![(Rule::GitBranch, false)]
    );

    // Mutually exclusive / duplicate `git worktree add` branch flags and
    // non-executing wrapper inspection flags register nothing.
    check_none(&[
        "git worktree add -b a -b b ../wt",
        "git worktree add -b a -B b ../wt",
        "git worktree add -B b -b a ../wt",
        "git worktree add -d -b a ../wt",
        "git worktree add --detach -b a ../wt",
        "git worktree add -db a ../wt",
        "git worktree add -d -B a ../wt",
    ]);
    for non_exec in [
        "command -pv git branch existing",
        "command -pV git branch existing",
        "env --version git branch existing",
        "env --split-string=true git branch existing",
        "env -Strue git branch existing",
        "env -iStrue git branch existing",
        "sudo -V git branch existing",
        "sudo -ll git branch existing",
        "sudo -nl git branch existing",
        "sudo -kl git branch existing",
        "sudo -e git branch existing",
        "sudo -k",
        "timeout --version git branch existing",
        "nice --version git branch existing",
    ] {
        assert!(
            flags(non_exec, &default_cfg).is_empty(),
            "non-executing wrapper `{non_exec}` must register nothing"
        );
    }
}
