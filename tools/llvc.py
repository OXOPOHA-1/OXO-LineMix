"""Makes the two files the "network" voice is built and tested with, from the
published LLVC checkpoint (https://github.com/KoeAI/LLVC, MIT, Koe AI). Run
once, by hand; the files it makes are kept in the repository.

    python tools/llvc.py weights <llvc_nc.pth> crates/engine/src/fx/voice_net/llvc.bin
    python tools/llvc.py reference <LLVC repository> <llvc_nc.pth> crates/engine/src/fx/voice_net/llvc_reference.bin

Needs torch and numpy. The weights file, little-endian: the eight letters
LLVCNET1, a checksum (64-bit FNV-1a over what follows, eight bytes at a
time, the last padded with zeros), then the tables in the order of `tables`
below. A table: its kind (one byte), rows and columns (u32 each) and its
numbers. Kind 0 is plain 32-bit floats. Kind 1, for the large tables, is one
32-bit scale a row and 16-bit whole numbers: over five clips of speech the
sound differs from the 32-bit network's by -72 to -75 dB, over two
recordings of single letters by -67, where 16-bit floats, half the size as
well, differ by -53 to -61 dB.
"""

import json
import os
import struct
import sys
import types

import numpy as np
import torch
import torch.nn.functional as F

DECODER = "mask_gen.decoder.tf_dec_layers.0."
CHUNK = 208
AHEAD = 32


def read(path):
    return torch.load(path, map_location="cpu", weights_only=True)["model"]


def label(state):
    """The label is always 0 (one target voice), so its embedding is one
    fixed row of numbers: worked out here, once."""
    get = lambda name: state["label_embedding." + name]
    x = get("0.bias")
    x = F.relu(F.layer_norm(x, (512,), get("1.weight"), get("1.bias")))
    x = F.linear(x, get("3.weight"), get("3.bias"))
    return F.relu(F.layer_norm(x, (512,), get("4.weight"), get("4.bias")))


def tables(state):
    """Every table in the order the program reads them, as (name, rows by columns)."""
    s = {name: value.float() for name, value in state.items()}
    flat = lambda name: (name, s[name].reshape(1, -1))
    wide = lambda name, rows: (name, s[name].reshape(rows, -1))
    yield wide("in_conv.0.weight", 512)
    yield "label", label(s).reshape(1, -1)
    for layer in range(8):
        at = f"mask_gen.encoder.dcc_layers.dcc_{layer}.layers."
        yield at + "0.weight", s[at + "0.weight"].reshape(512, 3).T
        yield flat(at + "0.bias")
        yield flat(at + "1.weight")
        yield flat(at + "1.bias")
        yield wide(at + "3.weight", 512)
        yield flat(at + "3.bias")
        yield flat(at + "4.weight")
        yield flat(at + "4.bias")
    for name in ("proj_e2d_e", "proj_e2d_l"):
        yield f"mask_gen.{name}.0.weight", s[f"mask_gen.{name}.0.weight"].reshape(256, 2)
        yield flat(f"mask_gen.{name}.0.bias")
    yield flat("mask_gen.proj_d2e.0.weight")
    yield flat("mask_gen.proj_d2e.0.bias")
    yield "positions", s["mask_gen.decoder.pos_enc.pe"][0, :26]
    for name in ("self_attn", "multihead_attn"):
        yield wide(f"{DECODER}{name}.in_proj_weight", 768)
        yield flat(f"{DECODER}{name}.in_proj_bias")
        yield wide(f"{DECODER}{name}.out_proj.weight", 256)
        yield flat(f"{DECODER}{name}.out_proj.bias")
    for name, rows in (("linear1", 512), ("linear2", 256)):
        yield wide(f"{DECODER}{name}.weight", rows)
        yield flat(f"{DECODER}{name}.bias")
    for name in ("norm1", "norm2", "norm3"):
        yield flat(f"{DECODER}{name}.weight")
        yield flat(f"{DECODER}{name}.bias")
    yield "out_conv.0.weight", s["out_conv.0.weight"].reshape(512, 80).T


def is_large(table):
    return table.numel() > 20_000


def whole(table):
    """One scale a row, and 16-bit whole numbers."""
    scale = table.abs().amax(1, keepdim=True) / 32767
    return scale, torch.round(table / scale)


def checksum(data):
    value = 0xCBF29CE484222325
    for (word,) in struct.iter_unpack("<Q", data + bytes(-len(data) % 8)):
        value = ((value ^ word) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def write_weights(checkpoint, out):
    body = bytearray()
    for name, table in tables(read(checkpoint)):
        table = table.contiguous()
        assert torch.isfinite(table).all(), name
        body += struct.pack("<BII", int(is_large(table)), *table.shape)
        if is_large(table):
            scale, numbers = whole(table)
            body += scale.numpy().astype("<f4").tobytes()
            body += numbers.numpy().astype("<i2").tobytes()
        else:
            body += table.numpy().astype("<f4").tobytes()
    with open(out, "wb") as file:
        file.write(b"LLVCNET1" + struct.pack("<Q", checksum(bytes(body))) + body)
    print(f"{out}: {16 + len(body)} bytes")


def network(repository, state):
    """The published network, streaming."""
    # The one thing it takes from speechbrain is a table of positions, which
    # the checkpoint brings with it.
    class PositionalEncoding(torch.nn.Module):
        def __init__(self, size, max_len=200):
            super().__init__()
            self.register_buffer("pe", torch.zeros(1, max_len, size))

        def forward(self, x):
            return self.pe[:, : x.size(1)]

    name = "speechbrain.lobes.models.transformer.Transformer"
    for end in [i for i, c in enumerate(name) if c == "."] + [len(name)]:
        sys.modules[name[:end]] = types.ModuleType(name[:end])
    sys.modules[name].PositionalEncoding = PositionalEncoding
    sys.path.insert(0, repository)
    from model import Net

    with open(os.path.join(repository, "experiments", "llvc_nc", "config.json")) as file:
        net = Net(**json.load(file)["model_params"])
    net.load_state_dict(state)
    return net.eval()


def voice_like(chunks):
    """The sound of the test, made again in the program's own code (see
    `voice_like` in voice_net/tests.rs): a buzz with a vibrato, swelling, with
    a pause in the middle."""
    t = np.arange(chunks * CHUNK + AHEAD) / 16000.0
    phase = 2 * np.pi * 130.0 * t + 1.5 * np.sin(2 * np.pi * 4.0 * t)
    swell = np.maximum(np.sin(2 * np.pi * 1.6 * t), 0.0)
    return (0.2 * swell * sum(np.sin(h * phase) / h for h in range(1, 24))).astype(np.float32)


def stream(net, sound, chunks):
    """Chunk by chunk, as the reference's `infer_stream`: each chunk with the
    32 samples before it. The first chunk's are the first of the sound."""
    out = []
    with torch.inference_mode():
        enc, dec, buf = net.init_buffers(1, "cpu")
        for k in range(chunks):
            x = torch.from_numpy(sound[k * CHUNK : (k + 1) * CHUNK + AHEAD])[None, None]
            y, enc, dec, buf, _ = net(x, enc, dec, buf, None, pad=False)
            out.append(y[0, 0].numpy().copy())
    return out


def write_reference(repository, checkpoint, out):
    """The sound of a few chunks: by the network as it is in the weights file
    (rounded), and as published."""
    state = read(checkpoint)
    rounded = {}
    for name, value in state.items():
        table = value.float()
        if is_large(table) and "label" not in name and not name.endswith(".pe"):
            rows = table.reshape(512, 80).T if name == "out_conv.0.weight" else table.reshape(table.shape[0], -1)
            scale, numbers = whole(rows)
            rows = scale * numbers
            table = (rows.T if name == "out_conv.0.weight" else rows).reshape(table.shape)
        rounded[name] = table
    chunks = 60
    sound = voice_like(chunks)
    kept = (0, 1, 7, 30, 44, 59)
    results = [stream(network(repository, s), sound, chunks) for s in (rounded, state)]
    with open(out, "wb") as file:
        for result in results:
            for k in kept:
                file.write(result[k].astype("<f4").tobytes())
    a, b = (np.concatenate(r) for r in results)
    print(f"{out}: rounded weights differ by {10 * np.log10(((a - b) ** 2).mean() / (b ** 2).mean()):.1f} dB")


if __name__ == "__main__":
    commands = {"weights": write_weights, "reference": write_reference}
    if len(sys.argv) < 4 or sys.argv[1] not in commands:
        sys.exit(__doc__)
    commands[sys.argv[1]](*sys.argv[2:])
