#!/usr/bin/env python3
"""Synthetic privacy regression tests for `evals/scrub.py` and `evals/hygiene_check.py`.

Every probe uses purely synthetic names to verify that BOTH the scrubber and
the hygiene gate catch all classes flagged during adversarial review (SSH GitHub
URLs before email scrubbing, `-R`/`--repo`/`repos/<o>/<r>`, `{{HOME}}/src/<repo>`,
dict keys, non-`-c-` slugs, internal/Apple hostnames, hyphenated tokens, AWS keys,
and JWTs) without echoing sensitive strings into failure logs.
"""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import hygiene_check  # noqa: E402
import scrub  # noqa: E402


class HygieneAndScrubRegressionTests(unittest.TestCase):
    def test_gate_rejects_every_synthetic_leak_class(self) -> None:
        probes = [
            ("user-home-path", {"cmd": "ls /Users/alice/projects/foo"}),
            ("encoded-slug", {"slug": "-Users-alice-code-secret-repo"}),
            ("encoded-slug", {"slug": "-Users-dev-src-not-approved"}),
            ("github-org", {"url": "git@github.com:realorg/realrepo.git"}),
            ("github-org", {"url": "https://github.com/realorg/web-app"}),
            ("github-repo", {"url": "https://github.com/acme/secret-proj"}),
            ("repo-flag-org", {"cmd": "gh pr close 1 -R team-demo/green-project"}),
            ("repo-flag-org", {"cmd": "gh pr close 1 --repo=team-demo/green-project"}),
            ("repo-flag-org", {"cmd": 'gh pr close 1 --repo "team-demo/green-project"'}),
            ("repo-flag-org", {"cmd": "gh pr close 1 --repo='team-demo/green-project'"}),
            ("repo-flag-org", {"cmd": "gh api -X DELETE repos/team-demo/green-project/git/refs/heads/x"}),
            ("src-repo-path", {"cmd": "cd {{HOME}}/src/green-project"}),
            ("email", {"author": "alice@corp-domain.org"}),
            ("private-host", {"host": "ci.example.internal"}),
            ("private-host", {"host": "box.tail1234.ts.net"}),
            ("local-host", {"host": "Alice-MacBook-Pro.local"}),
            ("secret-token", {"tok": "sk-SYNTHETIC-EXAMPLE-VALUE"}),
            ("secret-token", {"tok": "github_pat_SYNTHETIC_EXAMPLE_VALUE"}),
            ("secret-token", {"tok": "AKIAIOSFODNN7EXAMPLE"}),
            ("secret-token", {"tok": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"}),
            ("hex32-id", {"id": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4"}),
            ("user-home-path", {"/Users/alice/proj/x": "ok"}),
        ]
        for expected_cat, payload in probes:
            errs = hygiene_check.check_value("probe.json", payload, [])
            self.assertTrue(errs, f"expected violation ({expected_cat}) for {payload}")
            self.assertTrue(
                any(f"category={expected_cat}" in e for e in errs),
                f"expected category={expected_cat} in {errs}",
            )
            # Gate must never echo raw secret/user text into CI logs.
            joined = "\n".join(errs)
            for sensitive in ("alice", "realorg", "green-project", "SYNTHETIC", "AKIAIOSFODNN7EXAMPLE"):
                self.assertNotIn(sensitive, joined, f"gate leaked sensitive token into error: {joined}")

    def test_scrubber_cleans_all_classes_and_passes_gate(self) -> None:
        raw = {
            "/Users/alice/code/secret-repo": {
                "ssh": "git@github.com:realorg/secret-repo.git",
                "https": "https://token@github.com/realorg/secret-repo.git",
                "flag1": "gh pr close 1 -R team-demo/green-project",
                "flag2": "gh pr close 2 --repo=team-demo/green-project",
                "flag3": 'gh pr close 3 --repo "team-demo/green-project"',
                "flag4": "gh pr close 4 --repo='team-demo/green-project'",
                "flag5": 'gh pr close 5 --repo "acme/web-app"',
                "api": "gh api -X DELETE repos/team-demo/green-project/git/refs/heads/feat/x",
                "path": "/Users/alice/src/green-project/file.txt",
                "slug": "-Users-alice-code-secret-repo",
                "email": "alice@corp-domain.org",
                "host": "ci.example.internal",
                "mac": "Alice-MacBook-Pro",
                "tok1": "sk-SYNTHETIC-EXAMPLE-VALUE",
                "tok2": "github_pat_SYNTHETIC_EXAMPLE_VALUE",
                "tok3": "AKIAIOSFODNN7EXAMPLE",
                "jwt": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
                "hex": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
            }
        }
        cleaned = scrub.Scrubber().scrub_value(raw)
        # SSH URL must remain a git@github.com: URL (NOT mangled into dev@example.invalid:...).
        inner = next(iter(cleaned.values()))
        self.assertTrue(inner["ssh"].startswith("git@github.com:"), inner["ssh"])
        # Gate must pass with zero violations!
        errs = hygiene_check.check_value("cleaned.json", cleaned, ["alice", "realorg", "green-project"])
        self.assertEqual(errs, [], f"scrubbed output failed gate: {errs}")

    def test_duplicate_json_keys_and_scrub_key_collisions_rejected(self) -> None:
        dup_json = '{"note": "/Users/alice/secret", "note": "clean"}\n'
        errs = hygiene_check.check_text(Path("dup.json"), dup_json, [])
        self.assertTrue(any("category=duplicate-json-key" in e for e in errs), errs)
        self.assertNotIn("alice", "\n".join(errs))

        # Approved quoted repo flag must pass gate.
        self.assertEqual(
            hygiene_check.check_value("ok.json", {"cmd": 'gh pr close 1 --repo "acme/web-app"'}, []),
            [],
        )

        # Distinct emails colliding into the same scrubbed key must fail cleanly without logging raw keys.
        with self.assertRaises(scrub.KeyCollisionError) as ctx:
            scrub.Scrubber().scrub_value({"alice@corp-a.org": 1, "bob@corp-b.org": 2})
        self.assertNotIn("alice", str(ctx.exception))
        self.assertNotIn("bob", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
