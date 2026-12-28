# rustcue (npm wrapper)

Downloads the matching prebuilt [rustcue](https://github.com/louisdibiasi/rustcue) release binary from GitHub Releases and verifies it using Node.js built-ins only (no runtime npm dependencies).

Install [FFmpeg and FFprobe](https://ffmpeg.org/download.html) for audio and video references. Subtitle-to-subtitle alignment works without FFmpeg.

## Install

```sh
npm install -g --allow-scripts=rustcue rustcue
```

The install script downloads the binary. Recent npm versions warn about install scripts that have not
been allowed, and newer ones block them.

## Supported prebuilt platforms

- Linux `x64` (`x86_64-unknown-linux-gnu`)
- macOS `arm64` (`aarch64-apple-darwin`)
- macOS `x64` (`x86_64-apple-darwin`)
- Windows `x64` (`x86_64-pc-windows-msvc`)

## Integrity verification and environment variables

The SHA-256 digest of every release archive ships inside this package (`checksums.json`). The
install script downloads the archive for your platform, compares it with that digest, and only then
extracts the `rustcue` executable into `vendor/`. A package without a digest for your platform
refuses to install.

- `RUSTCUE_SKIP_DOWNLOAD=1`: skip downloading during `npm install`.
- `RUSTCUE_BINARY_URL_BASE`: download the archive from a mirror. It is checked against the same digest.
- If you install with `--ignore-scripts`, run `node <path-to-rustcue>/scripts/install.js` afterwards.

## Tests

```sh
npm test
```

## License and credits

rustcue is a GPL-3.0-or-later fork of [kaegi/alass](https://github.com/kaegi/alass).
