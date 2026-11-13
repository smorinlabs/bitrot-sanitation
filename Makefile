# Toolchain prerequisites for brot. Run `make check` before `just all`.
MSRV := 1.96

.PHONY: check
check:
	@command -v cargo >/dev/null || { echo "missing: cargo (https://rustup.rs)"; exit 1; }
	@command -v just >/dev/null || { echo "missing: just (https://github.com/casey/just)"; exit 1; }
	@command -v git >/dev/null || { echo "missing: git"; exit 1; }
	@cargo nextest --version >/dev/null 2>&1 || { echo "missing: cargo-nextest 0.9.146 (cargo install cargo-nextest --locked)"; exit 1; }
	@cargo deny --version >/dev/null 2>&1 || { echo "missing: cargo-deny (cargo install cargo-deny --locked)"; exit 1; }
	@v=$$(rustc --version | awk '{print $$2}'); \
	  if [ "$$(printf '%s\n%s\n' "$(MSRV)" "$$v" | sort -V | head -1)" != "$(MSRV)" ]; then \
	    echo "rustc $$v is older than MSRV $(MSRV)"; exit 1; fi
	@echo "toolchain ok"
