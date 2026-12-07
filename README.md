# rusted 🦀

[![CI](https://github.com/kiruva/rusted/actions/workflows/ci.yml/badge.svg)](https://github.com/kiruva/rusted/actions/workflows/ci.yml)

Rust IDE. Small. Fast. Feel like home.

Built with egui. Talk to rust-analyzer. Debug with gdb.

## Can do

- IntelliSense. Complete, hover, go to definition, rename, inlay hints.
- Find. In file, in project, regex too.
- Run, test, debug. Click ▶ next to `main` or test.
- Breakpoints, step, watch variables.
- CPU profiler. Find slow code.
- Tests panel. Run all, rerun failed.
- Terminal inside. Many tabs.
- Markdown preview. Side by side.
- Reload file when changed on disk.
- Three themes. Nord, Tokyo Night, Light.
- Own title bar. No double bar.
- Rebind keys.

## Need

- Rust (via [rustup](https://rustup.rs))
- `rust-analyzer`, `rust-src`, `rustfmt`, `clippy`
- `gdb` 14+ with Python, for debug (macOS: `lldb-dap`)
- C compiler, for profiler
- `git`, for explorer colours

Missing something? Settings → Dependencies tell you. Give install command too.

```sh
rustup component add rust-analyzer rust-src rustfmt clippy
```

## Build

```sh
cargo build --release
./target/release/rusted path/to/project
```

Want in app launcher, with icon? Linux:

```sh
scripts/install-desktop.sh
```

## Keys

| Key | Do |
|---|---|
| `Ctrl+P` | Go to file |
| `Ctrl+Shift+P` | All commands |
| `Ctrl+T` | Go to symbol |
| `Ctrl+Shift+F` | Find in files |
| `F12` | Go to definition |
| `F2` | Rename |
| `Ctrl+.` | Quick fix |
| `F5` | Debug |
| `F9` | Breakpoint |
| `Ctrl+F5` | Run at cursor |
| `` Ctrl+` `` | Terminal |
| `Ctrl+Shift+V` | Markdown preview |
| `Ctrl+,` | Settings |

Not like? Change in Settings → Key Bindings.

## Config

Live in `~/.config/rusted/`.

- `settings.json` theme, font, title bar
- `keybindings.json` only your changed keys

## Help

Want fix or add? Read [CONTRIBUTING](CONTRIBUTING.md).

## License

MIT. See [LICENSE](LICENSE).
