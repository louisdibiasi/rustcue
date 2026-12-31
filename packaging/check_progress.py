"""Check the captured-pipe progress contract with a built rustcue executable."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile


# AutoSubSync's alass progress matcher.
PROGRESS = re.compile(rb"^\s*\d+\s*/\s*\d+\s+\[[=>\- ]+\]\s*(\d{1,3}(?:\.\d+)?)\s*%.*$")
OPT_IN = "RUSTCUE_ALASS_PROGRESS"
FIXTURES = Path(__file__).resolve().parents[1] / "test_data" / "rename-baseline"


def check(binary):
    env = dict(os.environ, TERM="dumb")
    env.pop(OPT_IN, None)
    with tempfile.TemporaryDirectory() as scratch:
        output = Path(scratch) / "fixed.srt"
        args = [binary, FIXTURES / "reference.srt", FIXTURES / "offset.srt", output, "-g"]
        for flags in ([], ["--json"]):
            default = subprocess.run(args + flags, env=env, capture_output=True, check=True, timeout=30)
            expected_subtitle = output.read_bytes()
            opted_in = subprocess.run(args + flags, env=dict(env, **{OPT_IN: "1"}),
                                      capture_output=True, check=True, timeout=30)

            lines = opted_in.stderr.splitlines(keepends=True)
            percentages = [float(match[1]) for line in lines if (match := PROGRESS.match(line.rstrip()))]
            assert 3 <= len(percentages) <= 11, percentages
            assert percentages == sorted(set(percentages)), percentages
            assert percentages[0] == 0 and percentages[-1] == 100, percentages
            assert b"".join(line for line in lines if not PROGRESS.match(line.rstrip())) == default.stderr
            assert opted_in.stdout == default.stdout
            assert output.read_bytes() == expected_subtitle
            if flags:
                assert json.loads(opted_in.stdout)["written"] is True


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
