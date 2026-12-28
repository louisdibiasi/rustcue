# rustcue (npm wrapper)

Downloads the matching prebuilt [rustcue](https://github.com/louisdibiasi/rustcue) release binary from GitHub Releases and verifies it against the release `SHA256SUMS` file using Node.js built-ins only (no runtime npm dependencies).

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

- On `postinstall`, `scripts/install.js` fetches both `SHA256SUMS` and the platform archive over HTTPS, refuses HTTP downgrades, verifies the SHA-256 digest with `crypto.timingSafeEqual`, and extracts only the `rustcue` executable into `vendor/`.
- `RUSTCUE_SKIP_DOWNLOAD=1`: skip downloading during `npm install`.
- `RUSTCUE_BINARY_URL_BASE`: override the download base URL (HTTPS by default).
- If you install with `--ignore-scripts`, run `node <path-to-rustcue>/scripts/install.js` afterwards.

## Tests

```sh
npm test
```

## License and credits

rustcue is a GPL-3.0-or-later fork of [kaegi/alass](https://github.com/kaegi/alass).
