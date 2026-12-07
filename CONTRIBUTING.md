# Contributing

Want help? Good. Read short list.

## Start

```sh
git clone git@github.com:kiruva/rusted.git
cd rusted
cargo run -- path/to/project
```

Need tools? Settings → Dependencies tell you what missing.

## Before PR

```sh
cargo build
cargo test
cargo clippy
```

All green? Open PR. CI run same on Linux and macOS.

Slow tests need rust-analyzer and gdb. Run when touch LSP or debugger:

```sh
cargo test -- --ignored
```

## Code

- One feature, one module. `src/main.rs` big enough.
- Test new logic. Editor tests live in `src/editor/tests.rs`.
- UI code can test headless too. See `markdown.rs` tests.
- New command? Add to `Cmd` and `COMMANDS` in `palette.rs`. Default key go in `keymap.rs`.
- Colours come from `theme.rs`. No hard-coded colours.

## Commits

Small. Say what change.

Style: `feat: ...`, `fix: ...`, `docs: ...`, `ci: ...`, `refactor: ...`.

## Version

GitVersion count version from git. No edit version by hand.

Each merge to `main` bump patch. Want more? Put in commit message:

- `+semver: minor` new feature
- `+semver: major` break things
- `+semver: none` no bump

## Release

Actions → Release → Run workflow. It tag, build Linux and macOS, publish release.

## License

You contribute, you agree code is MIT. Same as [LICENSE](LICENSE).
