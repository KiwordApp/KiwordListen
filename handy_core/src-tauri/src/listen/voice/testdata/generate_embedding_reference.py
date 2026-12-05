# Generate the reference CAM++ speaker embedding for the consistency test
# (task 3.6) with the sherpa-onnx reference pipeline: kaldi-native-fbank
# features + SubtractGlobalMean + the bundled ONNX model, as shipped in the
# sherpa-onnx Python wheel.
#
# Usage: pip install sherpa_onnx && python generate_embedding_reference.py
# Output: embedding_reference.txt, 192 space-separated values in %.6e format.
# The Rust test in ../embedding.rs reads this via include_str! and asserts
# cosine similarity >= 0.999.

import os
import sys

import numpy as np
import sherpa_onnx

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from generate_fbank_reference import SR, signal

HERE = os.path.dirname(os.path.abspath(__file__))
MODEL_PATH = os.path.join(
    HERE, "..", "..", "..", "..", "resources", "models",
    "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
)


def main() -> None:
    config = sherpa_onnx.SpeakerEmbeddingExtractorConfig()
    config.model = os.path.abspath(MODEL_PATH)
    config.num_threads = 2
    config.provider = "cpu"
    config.debug = 0
    extractor = sherpa_onnx.SpeakerEmbeddingExtractor(config)

    samples = signal()
    stream = extractor.create_stream()
    stream.accept_waveform(SR, samples)
    stream.input_finished()
    embedding = extractor.compute(stream)

    out_path = os.path.join(HERE, "embedding_reference.txt")
    with open(out_path, "w") as f:
        f.write(" ".join(f"{v:.6e}" for v in embedding) + "\n")
    print(f"dim: {extractor.dim}, values: {len(embedding)} -> {out_path}")


if __name__ == "__main__":
    main()
