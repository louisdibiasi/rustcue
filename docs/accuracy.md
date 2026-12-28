# Accuracy baseline

This is a controlled benchmark, not a prediction of accuracy on arbitrary films or TV. The current branch and v0.2.0 were compared with an existing alass binary using `benchmark.py`. The input subtitles were made by altering existing captions, then the output timings were compared with those captions. Their timing was not independently verified for this run. A maximum cue endpoint error over 1,500 ms counts as bad.

![Median of per-case maximum errors on existing NASA references](accuracy.svg)

| Cases, default mode | v0.2.0 bad / total | Branch bad / total | alass bad / total |
| --- | ---: | ---: | ---: |
| Four NASA interviews and briefings, known cases | 3 / 15 | 3 / 15 | 10 / 15 |
| Two previously inspected NASA recordings | 6 / 6 | 6 / 6 | 6 / 6 |
| Generated subtitle references | 0 / 18 | 0 / 18 | 0 / 18 |
| Generated audio | 1 / 6 | 1 / 6 | 3 / 6 |

The two previously inspected recordings were labelled `held-out` in the script, but they are **not a fresh held-out set**: earlier work inspected their failures. The NASA material consists of English interviews and briefings, not a representative sample of films, TV or other subtitle languages. Results include original captions as well as altered copies; they measure agreement with those captions, not independently verified ground truth. Some synthetic-audio cases intentionally omit speech.

For branch default-mode runs, the 15 known NASA cases had one bad result without the recognized warning and two good results with a warning. The six previously inspected cases were all bad and all warned. Across the six generated-audio cases one was bad and warned, while two good results also warned. Across the 18 generated-subtitle cases none was bad and two warned. Warning statistics use the script's rustcue-specific warning text and are not comparable to alass diagnostics.

On the 84-minute Webb briefing, branch default-mode maximum error was 66.176 seconds with the original captions and 71.970 seconds with the artificial cut; both warned. No accuracy change was made or independently validated in this run.

Raw per-case results are in [accuracy-results.json](accuracy-results.json). The `before` build was compiled from `d41208a` (v0.2.0); `rustcue` was built from `a88ad08`. The existing alass executable was in a folder named for commit `874f02d`; its provenance was not independently verified. No ffsubsync installation was available. The measurements do not include runtime or memory.

To reproduce the baseline with the existing local media and binaries, see `python benchmark.py --help`. The script lists source pages and expected filenames. Run with `--legacy-media`, `--new-media`, and `--historical-audio`; it saves per-case results and logs outside the repository. It requires FFmpeg, and compares both default and `--no-split` modes. Results vary with source captions, tool versions and media availability.
