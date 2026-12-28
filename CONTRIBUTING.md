# Contributing

Install Rust and a C compiler, then build and test from the repository root:

```sh
cargo build --release --locked -p rustcue
cargo test --workspace --locked
```

Some folder tests need FFmpeg and FFprobe. To include ignored tests when they are available:

```sh
cargo test --locked -p rustcue --test cli -- --include-ignored
```

The npm wrapper in `npm/` has its own tests, which need Node.js 18 or newer:

```sh
cd npm
npm test
```

For a bad sync, include the command, its output and a small sample of the reference and subtitle that you are allowed to share. Describe the expected and actual timing. Remove private information before posting.

For pull requests, explain the problem and the change, keep the scope focused, and report the checks you ran. Add or update tests when behavior changes. Contributions are licensed under [GPL-3.0-or-later](LICENSE).
