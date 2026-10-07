empty_status: i3 status bar

## gate
- `python3 scripts/check.py` after edits
- Completed feature ends with `python3 scripts/install.py` (`cargo install --locked --force --path . --root ~/.local`), so installed binaries match tree
- Config or schema change: update `config.example.toml` in same change

## invariants
- Feature work: one commit, amended for fixups, as if right first time; standalone bugfix session: one fix commit, amended until done
- Every pushed change bumps `Cargo.toml` `package.version` and adds annotated tag `vX.Y.Z`; never push without both
- Bugfix bumps at least PATCH, feature at least MINOR, breaking change MAJOR
