# Package manifests

Nothing here is published automatically. The release workflow only builds the GitHub release;
every step below is run by hand by the owner, after that release exists.

| File | Goes to |
| --- | --- |
| `rustcue.scoop.json` | A Scoop bucket |
| `rustcue.winget.yaml` | A pull request to `microsoft/winget-pkgs` |
| `../npm/` | npm, with `npm publish` from that folder |
| the two crates | crates.io: `cargo publish -p rustcue-core`, then `cargo publish -p rustcue` |

`cargo publish --dry-run -p rustcue` fails until `rustcue-core` of the same version is on crates.io.

## After each release

1. Copy the Windows zip digest from the release's `SHA256SUMS` into both manifests, replacing
   `REPLACE_WITH_SHA256`.
2. Run `winget validate --manifest packaging/rustcue.winget.yaml`.
3. Check the package identifier and publisher before submitting.

The npm wrapper needs no edit: it reads `SHA256SUMS` from the release that matches its version.

FFmpeg and FFprobe are needed for audio and video references. To have WinGet install them too, add
`Gyan.FFmpeg` under `Dependencies.PackageDependencies`.

rustcue is a GPL-3.0-or-later fork of [kaegi/alass](https://github.com/kaegi/alass).
