# Embedded subtitle references

For a media reference, rustcue tries up to 16 eligible embedded SubRip, ASS/SSA, mov_text and WebVTT tracks. It tries default tracks first, then the remaining tracks in stream order. It skips tracks marked forced or whose title contains `forced`, `signs` or `sign only`. A candidate needs at least ten usable cues spanning at least half the media duration, with plausible endpoints. Rustcue decodes audio once, checks speech overlap across the timeline and tests whether nearby shifts fit groups of cues better. If no candidate passes, rustcue reuses the decoded audio for alignment. `--index` selects audio directly.

The checks can miss mistimed cues in dense or repetitive speech and can reject a good track. Forced tracks and media without usable audio require an explicit text track selection. PGS and VobSub image tracks are unsupported. Check results, especially for a different cut or sparse dialogue.

```sh
rustcue --list-tracks movie.mkv
rustcue --list-tracks movie.mkv --json
rustcue movie.mkv input.srt output.srt --subtitle-track 2
rustcue movie.mkv input.srt output.srt --force-audio
rustcue --folder "Season 1" --force-audio
```

The list contains absolute FFprobe stream indices, codec, language, title, forced/default flags and whether the codec is supported. `--subtitle-track` uses that exact text stream and reports an error if it cannot be extracted; it intentionally bypasses automatic quality and audio checks, so select only a track you trust. `--force-audio` skips embedded tracks. Normal diagnostics identify the reference on stderr; JSON results contain a `reference` string. Folder mode opens one reference per matched video and logs its choice. This changes the default for existing three-argument video calls; pass `--force-audio` for the previous audio-only behavior.
