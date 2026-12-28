# rustcue-core

This crate contains the subtitle alignment algorithm from kaegi's alass. It works with timed spans from subtitles or speech detection.

`align_nosplit` finds a single offset. `align` can apply different offsets to different spans. See the [project README](https://github.com/louisdibiasi/rustcue) for the command-line tool or run `cargo doc --locked -p rustcue-core --open` for the library API.
