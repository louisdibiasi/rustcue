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

## Publishing the npm wrapper

The package carries the digests it installs against, and they exist only after the release:

```sh
cd npm
node scripts/checksums.js   # writes checksums.json from this version's release
npm test
npm publish                 # refuses while a digest is missing
```

Commit the generated `checksums.json`. Until then a package built from this folder refuses to install.

FFmpeg and FFprobe are needed for audio and video references. To have WinGet install them too, add
`Gyan.FFmpeg` under `Dependencies.PackageDependencies`.

rustcue is a GPL-3.0-or-later fork of [kaegi/alass](https://github.com/kaegi/alass).
