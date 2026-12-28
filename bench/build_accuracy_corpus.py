"""Build timing fixtures from the pinned LibriVox corpus manifest.

Requires Python 3.11+ with PyAV (a build with libx264) and NumPy. Verified with
PyAV 18.1.0 and NumPy 2.5.3. The default output is rustcue-corpus/stage-1;
use --output-name for a separate rebuild. Use --offline with a verified cache.

Each item has a video with no embedded subtitle track, a reference SRT and a
timeline JSON. The SRT labels identify placed speech excerpts. Their start/end
times describe the inserted audio sample ranges, including short edge padding.
They do not describe word boundaries or contain a transcript. The video frames,
original instrumental score and noise are generated here. No media is kept in
the checkout. The corpus index gives paths relative to the output directory.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import tempfile
import urllib.parse
import urllib.request
import wave

import av
import numpy as np


RATE = 16_000
SAMPLES_PER_MS = RATE // 1000
FPS = 25
LIMIT = 5_000_000_000
HERE = Path(__file__).resolve().parent.parent
DEFAULT_CACHE = Path(os.environ.get("LOCALAPPDATA", tempfile.gettempdir()))
if "LOCALAPPDATA" in os.environ:
    DEFAULT_CACHE /= "Temp"
DEFAULT_CACHE /= "rustcue-corpus"


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def archive_url(url):
    parts = urllib.parse.urlsplit(url)
    return parts.scheme == "https" and (
        parts.netloc == "archive.org" or parts.netloc.endswith(".archive.org")
    )


class ArchiveRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not archive_url(newurl):
            raise ValueError(f"unexpected Archive redirect: {newurl}")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def acquire(source, cache, offline):
    url = source["url"]
    archive, filename = map(urllib.parse.unquote, url.split("/")[-2:])
    if not archive_url(url) or not all(
        re.fullmatch(r"[A-Za-z0-9_.-]+", name) and name not in {".", ".."}
        for name in (archive, filename)
    ):
        raise ValueError(f"invalid source URL: {url}")
    path = cache / "sources" / f"{archive}--{filename}"
    expected = source["bytes"], source["sha256"]
    if path.is_file() and path.stat().st_size == expected[0]:
        with path.open("rb") as local:
            if hashlib.file_digest(local, "sha256").hexdigest() == expected[1]:
                return path
    if offline:
        raise ValueError(f"missing or corrupt cached source: {path}")

    path.parent.mkdir(exist_ok=True)
    opener = urllib.request.build_opener(ArchiveRedirects())
    with (cache / "downloads.jsonl").open("a", encoding="utf-8") as log:
        print(json.dumps({"event": "start", "url": url, "bytes": expected[0]}), file=log, flush=True)
        received = 0
        checksum = hashlib.sha256()
        try:
            with tempfile.TemporaryDirectory(dir=path.parent) as scratch:
                partial = Path(scratch) / "download.part"
                with opener.open(url, timeout=45) as remote, partial.open("wb") as out:
                    actual_url = remote.url
                    while block := remote.read(256 * 1024):
                        received += len(block)
                        if received > expected[0]:
                            raise ValueError(f"download exceeds manifest size: {url}")
                        checksum.update(block)
                        out.write(block)
                if (received, checksum.hexdigest()) != expected:
                    raise ValueError(f"size or SHA-256 does not match manifest: {url}")
                partial.replace(path)
        except (OSError, ValueError) as error:
            print(json.dumps({"event": "failed", "url": url, "bytes": received, "error": str(error)}), file=log)
            raise
        print(json.dumps({"event": "verified", "url": url, "actual_url": actual_url,
                          "bytes": received, "sha256": checksum.hexdigest()}), file=log)
    return path


def decode(path):
    with av.open(str(path)) as container:
        resampler = av.AudioResampler(format="s16", layout="mono", rate=RATE)
        pcm = [out.to_ndarray()[0] for frame in container.decode(audio=0)
               for out in resampler.resample(frame)]
        pcm.extend(out.to_ndarray()[0] for out in resampler.resample(None))
    return np.concatenate(pcm)


def excerpts(pcm):
    """Choose quiet edit points on a 10 ms grid, before any scene mixing."""
    step = 10 * SAMPLES_PER_MS
    rms = np.empty(len(pcm) // step)
    # Work in blocks so the longest chapters do not need a float copy in memory.
    for start in range(0, len(rms), 6000):
        stop = min(start + 6000, len(rms))
        block = pcm[start * step:stop * step].reshape(-1, step).astype(np.float32)
        rms[start:stop] = np.sqrt(np.mean(np.square(block), axis=1))
    noise, typical = np.percentile(rms, [10, 70])
    quiet = rms < max(32, noise * 1.8, typical * 0.025)
    changes = np.flatnonzero(np.diff(quiet, prepend=False, append=False))
    # Leave out chapter announcements and sign-offs. Start/end only at quiet cuts.
    pauses = [(int(a), int(b)) for a, b in changes.reshape(-1, 2)
              if b - a >= 16 and a >= 2000 and b <= len(rms) - 1200]
    first = 0
    while first < len(pauses) - 1:
        left = pauses[first][1]
        next_cut = first + 1
        while next_cut < len(pauses) - 1 and pauses[next_cut][0] - left < 140:
            next_cut += 1
        right = pauses[next_cut][0]
        if right - left >= 40:
            yield (left - 4) * 10, (right + 5) * 10
        first = next_cut


def plan_scenes(length, recordings, rng):
    kinds = ("room", "score", "rain", "quiet")
    speech = ((source, start, end) for source, pcm in enumerate(recordings)
              for start, end in excerpts(pcm))
    upcoming = next(speech, None)
    cursor = 0
    scenes = []
    while cursor < length:
        kind = kinds[len(scenes) % len(kinds)]
        stop = min(length, cursor + int(rng.integers(32_000, 76_001)))
        cue_start = cursor + int(rng.integers(2200, 7801))
        cues = []
        while upcoming:
            source, start, end = upcoming
            cue_end = cue_start + (end - start)
            if cue_end + 1500 > stop:
                break
            cues.append({"start_ms": cue_start, "end_ms": cue_end,
                         "source_index": source, "source_start_ms": start, "source_end_ms": end})
            upcoming = next(speech, None)
            cue_start = cue_end + int(rng.integers(120, 861))
        scenes.append({"kind": kind, "start_ms": cursor, "end_ms": stop, "cues": cues})
        cursor = stop
    if upcoming is None:
        raise ValueError("ran out of distinct source speech before the end of the video")
    return scenes


def instrumental():
    """Render an original four-bar instrumental bed entirely in the builder."""
    bar = 2 * RATE
    score = np.zeros(bar * 4, dtype=np.float32)
    for index, root in enumerate((50, 57, 53, 48)):
        for beat, interval in enumerate((0, 7, 14, 10)):
            start = index * bar + beat * (bar // 4)
            end = min(len(score), start + RATE)
            t = np.arange(end - start, dtype=np.float32) / RATE
            freq = 440 * 2 ** ((root + interval - 69) / 12)
            phase = 2 * np.pi * freq * t
            envelope = np.minimum(t * 80, 1) * np.exp(-5 * t)
            score[start:end] += 1100 * envelope * (np.sin(phase) + 0.24 * np.sin(2 * phase))
    return score


def render_audio(path, scenes, recordings, rng):
    score = instrumental()
    with wave.open(str(path), "wb") as out:
        out.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        for scene in scenes:
            start, end = scene["start_ms"], scene["end_ms"]
            count = (end - start) * SAMPLES_PER_MS
            kind = scene["kind"]
            if kind == "score":
                background = np.resize(score, count)
            elif kind == "rain":
                # Layer fast hiss with a slowly varying bed.
                fast = rng.normal(0, 420, count).astype(np.float32)
                t = np.arange(count, dtype=np.float32) / RATE
                background = fast * (1.0 + 0.4 * np.sin(2 * np.pi * 0.37 * t))
                background += 280 * np.sin(2 * np.pi * 97 * t)
            elif kind == "room":
                t = np.arange(count, dtype=np.float32) / RATE
                background = rng.normal(0, 38, count).astype(np.float32)
                background += 89 * np.sin(2 * np.pi * 63 * t)
            else:
                background = np.zeros(count, dtype=np.float32)
            fade = min(RATE // 4, count // 2)
            ramp = np.linspace(0, 1, fade, dtype=np.float32)
            background[:fade] *= ramp
            background[-fade:] *= ramp[::-1]
            for cue in scene["cues"]:
                pcm = recordings[cue["source_index"]]
                a = cue["source_start_ms"] * SAMPLES_PER_MS
                b = cue["source_end_ms"] * SAMPLES_PER_MS
                voice = pcm[a:b].astype(np.float32)
                peak = np.max(np.abs(voice))
                voice *= min(24_000 / max(1, peak), 4.0)
                edge = min(len(voice) // 2, RATE // 100)
                attack = np.linspace(0, 1, edge, dtype=np.float32)
                voice[:edge] *= attack
                voice[-edge:] *= attack[::-1]
                offset = (cue["start_ms"] - start) * SAMPLES_PER_MS
                background[offset:offset + len(voice)] += voice
            out.writeframesraw(np.rint(background).clip(-32768, 32767).astype("<i2").tobytes())


def render_video(path, wav, scenes, seconds):
    palettes = {"room": (71, 57, 49), "score": (47, 55, 78),
                "rain": (32, 61, 66), "quiet": (18, 20, 25)}
    width, height = 160, 90
    with wave.open(str(wav), "rb") as sound, av.open(str(path), "w") as out:
        video = out.add_stream("libx264", rate=FPS, options={"preset": "ultrafast", "tune": "zerolatency"})
        video.width, video.height, video.pix_fmt = width, height, "yuv420p"
        video.codec_context.thread_count = 1
        audio = out.add_stream("pcm_s16le", rate=RATE)
        audio.layout = "mono"
        scene_index = 0
        picture = np.empty((height, width, 3), dtype=np.uint8)
        for second in range(seconds):
            for tick in range(FPS):
                index = second * FPS + tick
                time_ms = index * (1000 // FPS)
                while time_ms >= scenes[scene_index]["end_ms"]:
                    scene_index += 1
                color = palettes[scenes[scene_index]["kind"]]
                picture[:] = color
                x = index // 3 % (width - 36)
                picture[27:63, x:x + 36] = tuple(channel + 24 for channel in color)
                image = av.VideoFrame.from_ndarray(picture, format="rgb24")
                image.pts = index
                out.mux(video.encode(image))
                samples = np.frombuffer(sound.readframes(RATE // FPS), dtype="<i2")
                frame = av.AudioFrame.from_ndarray(samples.reshape(1, -1), format="s16", layout="mono")
                frame.pts = index * (RATE // FPS)
                frame.sample_rate = RATE
                out.mux(audio.encode(frame))
        out.mux(video.encode(None))
        out.mux(audio.encode(None))


def srt_time(ms):
    seconds, fraction = divmod(ms, 1000)
    minutes, seconds = divmod(seconds, 60)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{seconds:02},{fraction:03}"


def build_item(item, paths, output):
    item_id = item["id"]
    seed = int.from_bytes(hashlib.sha256(item_id.encode("ascii")).digest()[:8], "big")
    rng = np.random.Generator(np.random.PCG64(seed))
    recordings = [decode(path) for path in paths]
    scenes = plan_scenes(item["seconds"] * 1000, recordings, rng)
    cues = [cue for scene in scenes for cue in scene["cues"]]
    if len(cues) < 20 or cues[-1]["end_ms"] < (item["seconds"] - 60) * 1000:
        raise ValueError(f"insufficient dialogue coverage in {item_id}")

    prefix = output / item_id
    wav = prefix.with_suffix(".tmp.wav")
    render_audio(wav, scenes, recordings, rng)
    del recordings
    render_video(prefix.with_suffix(".mkv"), wav, scenes, item["seconds"])
    wav.unlink()
    srt = "".join(f"{i}\n{srt_time(cue['start_ms'])} --> {srt_time(cue['end_ms'])}\n"
                  f"Speech {i:04}\n\n" for i, cue in enumerate(cues, 1))
    prefix.with_suffix(".srt").write_text(srt, encoding="utf-8", newline="\n")
    write_json(prefix.with_suffix(".json"), {"sample_rate": RATE, "scenes": scenes})
    print(f"{item_id}: {item['seconds']} s, {len(cues)} cues, {len(scenes)} scenes", flush=True)
    return {**item, "video": f"{item_id}.mkv", "ground_truth": f"{item_id}.srt",
            "timeline": f"{item_id}.json", "cue_count": len(cues)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cache", type=Path, default=DEFAULT_CACHE, help="data directory outside the checkout")
    parser.add_argument("--output-name", default="stage-1", help="new directory name within the cache")
    parser.add_argument("--offline", action="store_true", help="require sources to be present and hash-valid")
    args = parser.parse_args()
    cache = args.cache.resolve()
    if cache.is_relative_to(HERE):
        parser.error("cache must be outside the checkout")
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]*", args.output_name):
        parser.error("output name must be a plain directory name")
    output = cache / args.output_name
    if output.exists():
        parser.error(f"output already exists: {output}")
    try:
        manifest_path = HERE / "accuracy-corpus.json"
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if manifest["schema"] != 1:
            raise ValueError("unsupported manifest version")
        items = manifest["items"]
        sources = [source for item in items for source in item["sources"]]
        if sum(source["bytes"] for source in sources) > LIMIT:
            raise ValueError("manifest exceeds the 5 GB download limit")
        cache.mkdir(parents=True, exist_ok=True)
        paths = [[acquire(source, cache, args.offline) for source in item["sources"]] for item in items]
        with tempfile.TemporaryDirectory(prefix="build-accuracy-", dir=cache) as scratch:
            staging = Path(scratch) / "corpus"
            staging.mkdir()
            built = [build_item(item, paths, staging) for item, paths in zip(items, paths, strict=True)]
            write_json(staging / "index.json", {"schema": 1, "items": built})
            staging.rename(output)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(output)


if __name__ == "__main__":
    main()
