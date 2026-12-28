# Format notes

rustcue supports SRT, ASS, SSA, VobSub IDX and MicroDVD SUB. For MicroDVD, supply the file's framerate with `--sub-fps-inc` or `--sub-fps-ref` when it differs from the 30 fps default. If you give a VobSub IDX output a new name, copy its binary SUB alongside it with the same new basename.

Folder mode pairs subtitles with videos by filename, including language suffixes such as `Show.en.srt` and `Show.mkv`. It skips unclear matches and low-confidence results and lists them in the summary. It leaves a subtitle unchanged when every cue would move by at most 110 ms. Only the named folder is scanned unless you add `--recursive`. A recursive run pairs files within each folder, never across folders, does not follow links to folders, and stops before changing anything if a subfolder cannot be read.

Each replacement keeps the original alongside it as `.bak`, then `.bak2` and so on. Close subtitle editors before a batch run. If a run is interrupted and a subtitle is missing, copy its backup to the original filename before rerunning.

Single-file jobs exit with code 3 and leave the output alone when an alignment is flagged as low confidence. Try a correctly timed subtitle reference, or use `--no-split -g` when only a constant delay is expected. Use `--max-offset <seconds>` to refuse any correction larger than a fixed amount. Use `--index` to select a different audio stream. If FFmpeg is outside PATH, set `RUSTCUE_FFMPEG_PATH` and `RUSTCUE_FFPROBE_PATH` to the full paths of the executables.

Rustcue refuses audio when FFmpeg reports that the file ended early. Other decoding errors produce a warning, as does audio shorter than the reported duration; that is normal for a track that ends before its video. Neither check finds every truncated file, so check damaged media before relying on the result.

In prior testing, an 84-minute briefing with a cut was still off by up to 72 seconds, and some bad results printed no warning. Watch lines from the start, middle and end before deleting a backup.
