# Package manifests

Pushing a version tag builds the GitHub release and then publishes both crates to crates.io with
[trusted publishing](https://crates.io/docs/trusted-publishing). Everything else is updated by hand.

| Channel | Where | After each release |
| --- | --- | --- |
| crates.io | `rustcue-core`, `rustcue` | Nothing |
| Scoop | [louisdibiasi/scoop-bucket](https://github.com/louisdibiasi/scoop-bucket) | Update version, URL and hash |
| Homebrew | [louisdibiasi/homebrew-tap](https://github.com/louisdibiasi/homebrew-tap) | Update version, URLs and hashes |
| npm | `../npm/` | Not published |
| winget | `rustcue.winget.yaml` | Not submitted |

Hashes are in the release's `SHA256SUMS`.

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
