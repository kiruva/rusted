<p align="center">
  <img src="assets/rusted.svg" width="128" height="128" alt="rusted icon">
</p>

<h1 align="center">rusted</h1>

<p align="center">
  <a href="https://github.com/kiruva/rusted/actions/workflows/ci.yml"><img src="https://github.com/kiruva/rusted/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
</p>

<p align="center">Rust IDE. Small. Fast. Feel like home.</p>

Built with egui. Talk to rust-analyzer. Debug with gdb or lldb.

> I'm a senior dev and have been coding something or other since before 2000. I'm also very picky about IDEs.
> There was never a lack of options, they just didn't tick my boxes. So I built my own, with a lot of love for coding.
>
> From me to you: happy coding. I hope rusted becomes a long-lasting companion on your Rust adventures.
>
> Kim Ruben

![rusted editing Advent of Code in Rust](docs/screenshots/hero.png)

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

## Look

**IntelliSense.** Type dot, see methods.

![Completion popup](docs/screenshots/completion.png)

**Debug.** Breakpoint, call stack, step.

![Stopped at a breakpoint](docs/screenshots/debug.png)

**Tests.** Whole project, one tree.

![Tests panel](docs/screenshots/tests.png)

**Markdown.** Preview side by side. Light theme too.

![Markdown preview](docs/screenshots/markdown.png)

**Commands.** All of them, one key.

![Command palette](docs/screenshots/palette.png)

**Dependencies.** Know what missing.

![Dependencies check](docs/screenshots/deps.png)

## Need

All:

- Rust (via [rustup](https://rustup.rs))
- `rust-analyzer`, `rust-src`, `rustfmt`, `clippy`
- `git`, for explorer colours

```sh
rustup component add rust-analyzer rust-src rustfmt clippy
```

Linux:

- C compiler (`gcc` or `clang`). Build need it, profiler too.
- `gdb` 14+ with Python, for debug

macOS:

- Xcode Command Line Tools. Give compiler, `lldb-dap` for debug, `codesign` for install.

```sh
xcode-select --install
```

No `lldb-dap` after? Update tools, or install full Xcode, or `brew install llvm`. rusted look in all three.

Missing something? Settings → Dependencies tell you. Give install command too.

## Build and install

```sh
make install
```

Build release. Install for you only, no sudo.

- Linux: `rusted` command in `~/.local/bin`, plus app launcher entry with icon.
- macOS: `rusted.app` in `~/Applications` (Launchpad, Spotlight), plus `rusted` command in `~/.local/bin`.

Not want? `make uninstall`. Settings stay.

No `~/.local/bin` in PATH? Add it, or `make install PREFIX=/somewhere`.

Then, like `code`:

```sh
rusted            # empty, open folder from inside
rusted .          # this folder
rusted ~/dev/aoc  # that folder
rusted notes.md   # just this file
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
