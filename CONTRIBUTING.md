# Contributing to marquee

Thanks for helping! The most useful contributions, in rough order:

1. **File names marquee gets wrong** — a bug report with the path (relative to the
   library folder) and what you expected. Even better: a parser test case (below).
2. Bug fixes, with a test where possible.
3. Features — please open an issue first so we can agree on the shape; marquee
   deliberately stays small (fast startup, low memory, few dependencies).

## Building

You need Rust ≥ 1.95 (via [rustup](https://rustup.rs)), a C compiler,
and `pkg-config` (no OpenSSL needed). mpv is needed to play anything, ffmpeg
(`ffprobe`) for file quality. See the table in the [README](README.md#install--build).

```sh
cargo build                     # debug build of everything
cargo run -p marquee-gui        # the app
cargo run -p marquee -- help    # the CLI
```

To try things without touching your real library, point both binaries at a
throwaway config and database:

```sh
cargo run -p marquee -- --config /tmp/m/config.toml --db /tmp/m/library.db add ~/Videos/test
cargo run -p marquee-gui -- --config /tmp/m/config.toml --db /tmp/m/library.db
```

## Tests and style

Before opening a pull request, all three must pass (CI runs exactly these):

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

- Formatting is `rustfmt` with the repo's `rustfmt.toml` (120 columns). Run `cargo fmt`.
- Clippy must be clean with warnings as errors.
- Public items in `marquee-core` need doc comments (`#![warn(missing_docs)]`).
- Keep `core` free of network code and async; it's shared by the CLI and the GUI.
- All SQL lives in `crates/core/src/db/`. Schema changes are **new** migration
  files (`005_….sql`) appended to `MIGRATIONS`; never edit a shipped one.
- The GUI's UI thread must never touch the disk, network or database — send a
  request to the backend threads instead (see [ARCHITECTURE.md](ARCHITECTURE.md)).
- New dependencies need a good reason; say why in the PR.

Optional checks:

- `cargo test -p marquee-core real_mpv -- --ignored` — plays a file with real mpv.
- `MARQUEE_SCREENSHOTS=/tmp/shots cargo run --release -p marquee-gui` — saves
  screenshots of the main screens and prints startup time and memory.

## Adding a parser test case

Parser tests are tables of paths in `crates/core/src/parse/tests.rs`:

```rust
// path relative to the library folder, library kind, expected result
movie(Movies, "Heat (1995) [tmdbid-949]/Heat (1995).mkv", "Heat", Some(1995));
ep(Tv, "Breaking Bad/Season 01/Breaking Bad S01E02.mkv", "Breaking Bad", 1, &[2]);
ep(Mixed, "Shows/Legion (2017) S01-S03/Legion (2017) S02/Legion - S02E04.mkv", "Legion", 2, &[4]);
unknown(Tv, "S01E01.mkv");
```

- `movie(kind, path, title, year)`, `ep(kind, path, show, season, &[episodes])`,
  `unknown(kind, path)`; kinds are `Movies`, `Tv`, `Mixed`.
- Add the case to the test function that fits (or a new one), run
  `cargo test -p marquee-core parse`, then fix the parser until it passes
  **without breaking the others**.
- Use made-up or generic release-group names; don't paste paths that reveal your
  own folders.
- If the change alters how existing files are grouped, bump `parse::VERSION`
  (`crates/core/src/parse/mod.rs`) so libraries re-parse once, and update
  [docs/naming.md](docs/naming.md).

## Pull requests

1. Fork, branch from `main` (`fix/anime-season-folders`, `feat/…`).
2. Keep a PR to one change; small commits with clear messages
   ("Parser: read season from 'Show Season 2' folders").
3. Add or update tests and docs (README / docs/ / CHANGELOG `Unreleased`).
4. Fill in the PR template; CI must be green.
5. A maintainer reviews; please be patient and open to changes.

By contributing you agree your work is dual-licensed under MIT OR Apache-2.0,
like the rest of the project.
