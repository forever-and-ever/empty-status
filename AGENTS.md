empty_status: i3 status bar

## gate
- `./check.py` after edits; `./check.py verify` runs same gate without writes; CI runs `./check.py deep`
- Done: `cargo install --locked --path .`, so installed binary matches tree
- Config or schema change: update `config.example.toml` in same change

## invariants
- Feature work: one commit, amended for fixups, as if right first time; standalone bugfix session: one fix commit, amended until done
- Every pushed change bumps `Cargo.toml` workspace `version` and adds signed annotated tag `vX.Y.Z`; never push without both
- Bugfix bumps at least PATCH, feature at least MINOR, breaking change MAJOR
- Release: push `main`, run `scripts/release X.Y.Z publish`, then push tag; Foundry publisher requires the version on crates.io
