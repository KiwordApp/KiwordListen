# Synthetic meeting generator for speaker-attribution verification (task 5.2).
#
# Turns LibriSpeech (en, CC BY 4.0) single-speaker utterances into a pair of
# 16 kHz mono WAVs — `near.wav` (the local mic) and `far.wav` (the remote
# participants heard through the loopback) — plus `ground_truth.json`
# describing which speaker produced each timed span. The pair feeds the
# offline replay harness (../replay.rs) so line-level attribution can be
# scored against a known reference (task 5.3).
#
# The far side is passed through a Teams-like link: Opus 16-24 kbps, a 48 kHz
# codec round-trip (resample) and a high-pass + FFT denoise, so the far
# embeddings see the same lossy artifacts a real loopback capture would carry.
# The near side stays clean (the local mic is not sent through the link).
#
# LibriSpeech is FLAC at 16 kHz mono; ffmpeg does all decoding, encoding and
# resampling, so the script needs no Python packages beyond the standard
# library.
#
# Usage:
#   python synthesize_meeting.py --download            # fetch dev/test-clean
#   python synthesize_meeting.py                       # generate into --out
#
# Options (see --help): --corpus, --out, --speakers, --near, --far,
# --minutes, --opus-kbps, --seed, --ffmpeg.

import argparse
import array
import json
import os
import random
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import wave

SAMPLE_RATE = 16000
LIBRISPEECH_SPLITS = ("dev-clean", "test-clean")
# OpenSLR 12: LibriSpeech ASR corpus, CC BY 4.0. Archives extract to
# LibriSpeech/<split>/...
LIBRISPEECH_URLS = {
    split: f"https://www.openslr.org/resources/12/{split}.tar.gz"
    for split in LIBRISPEECH_SPLITS
}


def need_ffmpeg(path: str | None) -> str:
    exe = path or shutil.which("ffmpeg")
    if not exe:
        sys.exit("ffmpeg not found; install it or pass --ffmpeg")
    return exe


def download_librispeech(corpus_root: str) -> None:
    # Fetch and extract each split so that `corpus_root/<split>/...` appears,
    # dropping the archive's own `LibriSpeech/` prefix. Archives are cached in
    # `<corpus_root>/.cache` and reused on the next run.
    cache = os.path.join(corpus_root, ".cache")
    os.makedirs(cache, exist_ok=True)
    for split, url in LIBRISPEECH_URLS.items():
        if os.path.isdir(os.path.join(corpus_root, split)):
            print(f"{split}: already extracted")
            continue
        tar_path = os.path.join(cache, f"{split}.tar.gz")
        if not os.path.isfile(tar_path):
            print(f"downloading {url} ...")
            urllib.request.urlretrieve(url, tar_path)
        print(f"extracting {split} ...")
        with tarfile.open(tar_path) as tar:
            for member in tar.getmembers():
                name = member.name
                if name.startswith("LibriSpeech/"):
                    name = name[len("LibriSpeech/") :]
                if not name:
                    continue
                member.name = name
                tar.extract(member, path=corpus_root, filter="data")
        print(f"{split}: done")


def discover_speakers(corpus_root: str) -> dict[str, list[tuple[str, str]]]:
    # Returns {speaker_id: [(flac_path, transcript), ...]} across all splits.
    speakers: dict[str, list[tuple[str, str]]] = {}
    for split in LIBRISPEECH_SPLITS:
        split_dir = os.path.join(corpus_root, split)
        if not os.path.isdir(split_dir):
            continue
        for speaker in sorted(os.listdir(split_dir)):
            speaker_dir = os.path.join(split_dir, speaker)
            if not os.path.isdir(speaker_dir):
                continue
            utterances: list[tuple[str, str]] = []
            for chapter in sorted(os.listdir(speaker_dir)):
                chapter_dir = os.path.join(speaker_dir, chapter)
                if not os.path.isdir(chapter_dir):
                    continue
                # Transcripts live in "<speaker>-<chapter>.trans.txt"; the first
                # token is the utterance id matching the FLAC basename.
                texts: dict[str, str] = {}
                trans = os.path.join(chapter_dir, f"{speaker}-{chapter}.trans.txt")
                if os.path.isfile(trans):
                    with open(trans, encoding="utf-8") as handle:
                        for line in handle:
                            line = line.strip()
                            if line:
                                uid, _, text = line.partition(" ")
                                texts[uid] = text
                for name in sorted(os.listdir(chapter_dir)):
                    if name.endswith(".flac"):
                        uid = name[: -len(".flac")]
                        utterances.append(
                            (os.path.join(chapter_dir, name), texts.get(uid, ""))
                        )
            if utterances:
                speakers[speaker] = utterances
    return speakers


def decode_pcm(ffmpeg: str, args: list[str]) -> array.array:
    proc = subprocess.run(
        [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    )
    samples = array.array("h")
    samples.frombytes(proc.stdout)
    return samples


def decode_near(ffmpeg: str, flac: str) -> array.array:
    # Local mic side: a clean decode, no link simulation.
    return decode_pcm(
        ffmpeg, ["-i", flac, "-ac", "1", "-ar", str(SAMPLE_RATE), "-f", "s16le", "-"]
    )


def decode_far(ffmpeg: str, flac: str, kbps: int, tmp_dir: str) -> array.array:
    # Remote side: Opus encode/decode at `kbps` through 48 kHz (the codec's
    # native rate, so the round-trip resamples), with a high-pass + FFT
    # denoise standing in for the link's speech enhancement.
    opus = os.path.join(tmp_dir, "link.opus")
    subprocess.run(
        [
            ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-i", flac, "-ac", "1", "-ar", "48000",
            "-af", "highpass=f=80,afftdn=nr=12",
            "-c:a", "libopus", "-b:a", f"{kbps}k", opus,
        ],
        check=True,
    )
    return decode_pcm(
        ffmpeg, ["-i", opus, "-ac", "1", "-ar", str(SAMPLE_RATE), "-f", "s16le", "-"]
    )


def build_meeting(args: argparse.Namespace) -> None:
    ffmpeg = need_ffmpeg(args.ffmpeg)
    speakers = discover_speakers(args.corpus)
    if len(speakers) < args.near + args.far:
        sys.exit(
            f"need {args.near + args.far} speakers, found {len(speakers)} in {args.corpus}"
        )

    rng = random.Random(args.seed)
    chosen = rng.sample(sorted(speakers), args.near + args.far)
    near_speakers = chosen[: args.near]
    far_speakers = chosen[args.near :]
    # Per-speaker utterance queue, shuffled once; a speaker is reshuffled only
    # if the meeting outlasts its utterances.
    queues: dict[str, list[tuple[str, str]]] = {}
    for speaker in chosen:
        pool = list(speakers[speaker])
        rng.shuffle(pool)
        queues[speaker] = pool

    def next_utterance(speaker: str) -> tuple[str, str]:
        if not queues[speaker]:
            pool = list(speakers[speaker])
            rng.shuffle(pool)
            queues[speaker] = pool
        return queues[speaker].pop()

    target_ms = args.minutes * 60 * 1000
    near_buf: array.array = array.array("h")
    far_buf: array.array = array.array("h")
    # One global clock: a side is silent while the other speaks, so the pair is
    # a realistic meeting rather than two overlapping monologues (per-side
    # cursors left both sides voiced almost everywhere, which the echo guard
    # then rightly refused to label).
    cursor = 0  # end of the last placed turn, in samples
    last_end = {"near": 0, "far": 0}  # per-side end of that side's last turn
    turns: list[dict] = []
    turn_counts = {s: 0 for s in chosen}

    tmp_dir = tempfile.mkdtemp(prefix="listen-synth-")
    guard = 0
    try:
        while True:
            guard += 1
            if guard > 20000:
                sys.exit("too many turns; check the corpus and durations")
            done = cursor * 1000 // SAMPLE_RATE
            if done >= target_ms and all(
                turn_counts[s] >= args.min_turns for s in chosen
            ):
                break

            side = "far" if rng.random() < args.far_weight else "near"
            rosters = near_speakers if side == "near" else far_speakers
            speaker = rng.choice(rosters)
            flac, text = next_utterance(speaker)
            samples = (
                decode_near(ffmpeg, flac)
                if side == "near"
                else decode_far(ffmpeg, flac, args.opus_kbps, tmp_dir)
            )
            if not samples:
                continue

            gap = rng.randint(args.gap_lo_ms, args.gap_hi_ms)
            start = cursor + gap * SAMPLE_RATE // 1000
            # Cross-side overlap: sometimes start before the previous turn ends
            # so the endpointer sees both sides voiced at once (echo-guard and
            # overlap paths get exercised); never before this side's own last
            # turn, which would overwrite it.
            if rng.random() < args.overlap_prob:
                start = max(
                    last_end[side],
                    cursor - args.overlap_ms * SAMPLE_RATE // 1000,
                )

            end = start + len(samples)
            buffer = near_buf if side == "near" else far_buf
            if len(buffer) < end:
                buffer.extend([0] * (end - len(buffer)))
            buffer[start:end] = samples
            cursor = max(cursor, end)
            last_end[side] = end
            turn_counts[speaker] += 1
            turns.append(
                {
                    "side": side,
                    "speaker": speaker,
                    "start_ms": start * 1000 // SAMPLE_RATE,
                    "end_ms": end * 1000 // SAMPLE_RATE,
                    "text": text,
                }
            )
    finally:
        shutil.rmtree(tmp_dir, ignore_errors=True)

    length = max(len(near_buf), len(far_buf)) + SAMPLE_RATE  # 1 s trailing pad
    near_buf.extend([0] * (length - len(near_buf)))
    far_buf.extend([0] * (length - len(far_buf)))

    os.makedirs(args.out, exist_ok=True)
    write_wav(os.path.join(args.out, "near.wav"), near_buf)
    write_wav(os.path.join(args.out, "far.wav"), far_buf)
    ground_truth = {
        "sample_rate": SAMPLE_RATE,
        "near_speakers": near_speakers,
        "far_speakers": far_speakers,
        "duration_ms": length * 1000 // SAMPLE_RATE,
        "utterances": sorted(turns, key=lambda t: t["start_ms"]),
    }
    truth_path = os.path.join(args.out, "ground_truth.json")
    with open(truth_path, "w", encoding="utf-8") as handle:
        json.dump(ground_truth, handle, ensure_ascii=False, indent=2)

    print(
        f"wrote near.wav + far.wav + ground_truth.json to {args.out}\n"
        f"  {len(turns)} utterances, {ground_truth['duration_ms'] / 1000:.1f} s, "
        f"near={near_speakers} far={far_speakers}"
    )


def write_wav(path: str, samples: array.array) -> None:
    with wave.open(path, "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(SAMPLE_RATE)
        handle.writeframes(samples.tobytes())


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Build synthetic near/far meeting WAVs from LibriSpeech (task 5.2)."
    )
    parser.add_argument(
        "--corpus",
        default=os.path.join(tempfile.gettempdir(), "librispeech"),
        help="directory holding the dev-clean/test-clean splits",
    )
    parser.add_argument(
        "--out",
        default=os.path.join(tempfile.gettempdir(), "listen_synth"),
        help="output directory for near.wav/far.wav/ground_truth.json",
    )
    parser.add_argument(
        "--download",
        action="store_true",
        help="download and extract LibriSpeech dev-clean/test-clean first",
    )
    parser.add_argument("--near", type=int, default=1, help="local-mic speakers")
    parser.add_argument("--far", type=int, default=3, help="remote speakers")
    parser.add_argument("--minutes", type=int, default=5, help="meeting length")
    parser.add_argument("--min-turns", type=int, default=2, help="min turns/speaker")
    parser.add_argument("--opus-kbps", type=int, default=24, help="Opus bitrate")
    parser.add_argument("--far-weight", type=float, default=0.65, help="far turn share")
    parser.add_argument("--gap-lo-ms", type=int, default=400, dest="gap_lo_ms")
    parser.add_argument("--gap-hi-ms", type=int, default=1200, dest="gap_hi_ms")
    parser.add_argument("--overlap-prob", type=float, default=0.15, dest="overlap_prob")
    parser.add_argument("--overlap-ms", type=int, default=400, dest="overlap_ms")
    parser.add_argument("--seed", type=int, default=20261201, help="RNG seed")
    parser.add_argument("--ffmpeg", default=None, help="path to the ffmpeg binary")
    return parser.parse_args()


def main() -> None:
    args = parse_args()
    if args.download:
        download_librispeech(args.corpus)
    build_meeting(args)


if __name__ == "__main__":
    main()
