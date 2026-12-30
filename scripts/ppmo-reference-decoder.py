#!/usr/bin/env python3
"""A PPMO decoder written from docs/FORMAT.md alone, to check that page.

It is slow and plain on purpose. Standard library only.

    ppmo-reference-decoder.py                 check testdata/vectors and golden
    ppmo-reference-decoder.py IN.ppmo OUT     decode one archive
"""

import hashlib
import struct
import sys
import zlib
from pathlib import Path

MAX_CODE_LEN = 15
# This decoder's own limits, as FORMAT.md allows.
MAX_BLOCK = 16 * 1024 * 1024
MAX_TOTAL = 1024 * 1024 * 1024
MAX_BLOCKS = 1 << 20


class Refused(Exception):
    """The input is not a valid archive, or is over the limits."""


def require(condition, why):
    if not condition:
        raise Refused(why)


def slots(first, plain, per_step, count):
    """Base values and extra bits of DEFLATE-like slots."""
    table, base = [], first
    for slot in range(count):
        extra = 0 if slot < plain else (slot - plain) // per_step + 1
        table.append((base, extra))
        base += 1 << extra
    return table


# Symbols 257..284, then 285, which is 258 with no extra bits.
LENGTHS = slots(3, 8, 4, 28) + [(258, 0)]
DISTANCES = slots(1, 4, 2, 30)


class Bits:
    """A bit stream, most significant bit first."""

    def __init__(self, data):
        self.data = data
        self.at = 0

    def left(self):
        return len(self.data) * 8 - self.at

    def take(self, count):
        require(count <= self.left(), "the stream ends too early")
        value = 0
        for _ in range(count):
            bit = (self.data[self.at >> 3] >> (7 - (self.at & 7))) & 1
            value = (value << 1) | bit
            self.at += 1
        return value


def canonical(lengths):
    """{(length, code): symbol} for {symbol: length}."""
    require(all(1 <= n <= MAX_CODE_LEN for n in lengths.values()), "code length")
    room = sum(1 << (MAX_CODE_LEN - n) for n in lengths.values())
    require(room <= 1 << MAX_CODE_LEN, "no room for the codes")
    codes, code, previous = {}, 0, None
    for length, symbol in sorted((n, s) for s, n in lengths.items()):
        if previous is not None:
            code = (code + 1) << (length - previous)
        codes[(length, code)] = symbol
        previous = length
    return codes


def symbol_from(bits, codes):
    code = 0
    for length in range(1, MAX_CODE_LEN + 1):
        code = (code << 1) | bits.take(1)
        if (length, code) in codes:
            return codes[(length, code)]
    raise Refused("a pattern that is no code")


def copy(out, distance, length):
    for _ in range(length):
        out.append(out[-distance])


def packed_v2(data, size):
    require(len(data) >= 40, "no room for the maps")
    lit_map = int.from_bytes(data[:36], "little")
    dist_map = int.from_bytes(data[36:40], "little")
    require(lit_map >> 286 == 0 and dist_map >> 30 == 0, "unused map bit")
    lit = [s for s in range(286) if lit_map >> s & 1]
    dist = [s for s in range(30) if dist_map >> s & 1]
    count = len(lit) + len(dist)
    end = 40 + (count + 1) // 2
    require(len(data) >= end, "no room for the code lengths")
    nibbles = [n for byte in data[40:end] for n in (byte >> 4, byte & 15)]
    require(count % 2 == 0 or nibbles[count] == 0, "unused half byte")
    lit_codes = canonical(dict(zip(lit, nibbles)))
    dist_codes = canonical(dict(zip(dist, nibbles[len(lit) :])))
    require(256 in lit, "no end symbol")

    bits, out = Bits(data[end:]), bytearray()
    while True:
        symbol = symbol_from(bits, lit_codes)
        if symbol < 256:
            require(len(out) < size, "too long")
            out.append(symbol)
        elif symbol == 256:
            break
        else:
            base, extra = LENGTHS[symbol - 257]
            length = base + bits.take(extra)
            base, extra = DISTANCES[symbol_from(bits, dist_codes)]
            distance = base + bits.take(extra)
            require(distance <= len(out), "copy before the start")
            require(len(out) + length <= size, "too long")
            copy(out, distance, length)
    require(len(out) == size, "too short")
    require(bits.left() < 8, "bytes after the end symbol")
    return bytes(out)


def block_v2(payload, size):
    require(len(payload) >= 1, "no kind byte")
    kind, body = payload[0], payload[1:]
    require(kind in (0, 1), "unknown kind")
    if kind == 0:
        require(len(body) == size, "stored length")
        return bytes(body)
    require(len(body) < size, "packed block not shorter than its data")
    return packed_v2(body, size)


def block_v1(payload, size):
    require(len(payload) >= 10, "too short")
    pivot, left_count, entries = struct.unpack_from("<IIH", payload)
    require(pivot <= size, "pivot")
    require(1 <= entries <= 516, "table size")
    end = 10 + 3 * entries
    require(len(payload) >= end, "table cut short")
    lengths = {}
    for symbol, length in struct.iter_unpack("<HB", payload[10:end]):
        require(symbol <= 515 and symbol not in lengths, "table symbol")
        lengths[symbol] = length
    codes = canonical(lengths)
    require(515 in lengths, "no end symbol")

    bits, tokens = Bits(payload[end:]), []
    while True:
        symbol = symbol_from(bits, codes)
        if symbol == 515:
            break
        require(len(tokens) < size, "too many tokens")
        if symbol < 256:
            tokens.append((symbol, None))
        else:
            tokens.append((symbol - 256, bits.take(16)))
    require(bits.left() < 8, "bytes after the end symbol")
    require(left_count <= len(tokens), "left token count")

    def part(tokens, wanted):
        out = bytearray()
        for value, distance in tokens:
            if distance is None:
                require(len(out) < wanted, "part too long")
                out.append(value)
            else:
                require(value >= 4 and 1 <= distance <= len(out), "bad copy")
                require(len(out) + value <= wanted, "part too long")
                copy(out, distance, value)
        require(len(out) == wanted, "part too short")
        return bytes(out)

    return part(tokens[:left_count], pivot) + part(tokens[left_count:], size - pivot)


def decode(archive):
    require(len(archive) >= 26, "no header")
    magic, version, _flags, count, total, block_size, crc = struct.unpack_from(
        "<4sBBIQII", archive
    )
    require(magic == b"PPMO", "magic")
    require(version in (1, 2), "version")
    require(zlib.crc32(archive[:22]) == crc, "header checksum")
    require(block_size > 0, "block size")
    require(
        min(block_size, total) <= MAX_BLOCK and total <= MAX_TOTAL and count <= MAX_BLOCKS,
        "over the limits",
    )
    at = 26 + 12 * count
    require(len(archive) >= at, "directory cut short")
    directory = list(struct.iter_unpack("<III", archive[26:at]))
    for index, (packed, plain, _) in enumerate(directory):
        if index + 1 < count:
            require(plain == block_size, "block length")
        else:
            require(1 <= plain <= block_size, "last block length")
        if version == 2:
            require(1 <= packed <= plain + 1, "compressed length")
        else:
            require(packed <= 1560 + 4 * plain, "compressed length")
    require(sum(plain for _, plain, _ in directory) == total, "total size")
    require(sum(packed for packed, _, _ in directory) == len(archive) - at, "file length")

    out = bytearray()
    for packed, plain, crc in directory:
        payload = archive[at : at + packed]
        block = (block_v1 if version == 1 else block_v2)(payload, plain)
        require(zlib.crc32(block) == crc, "block checksum")
        out += block
        at += packed
    return bytes(out)


def check_vectors(folder):
    """Every line of the manifest; returns how many were checked."""
    count = 0
    for line in (folder / "MANIFEST").read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        verdict, name, digest, plain_name, plain_digest = line.split()
        archive = (folder / name).read_bytes()
        assert hashlib.sha256(archive).hexdigest() == digest, f"{name}: changed"
        if verdict == "accept":
            plain = (folder / plain_name).read_bytes()
            assert hashlib.sha256(plain).hexdigest() == plain_digest, plain_name
            assert decode(archive) == plain, f"{name}: decodes wrongly"
        else:
            assert verdict == "refuse", line
            try:
                decode(archive)
            except Refused:
                pass
            else:
                raise AssertionError(f"{name}: accepted")
        count += 1
    return count


def golden_text(length):
    words = (
        b"It was the best of times, it was the worst of times, it was the age of wisdom, "
        b"it was the age of foolishness, it was the epoch of belief. "
    )
    return (words * (length // len(words) + 1))[:length]


def golden_noise(length):
    mask = (1 << 64) - 1
    return bytes(
        ((i * 6364136223846793005 + 1442695040888963407) & mask) >> 56
        for i in range(length)
    )


def golden_mixed(length):
    words, noise = golden_text(length), golden_noise(length)
    out = bytearray()
    for i, start in enumerate(range(0, length, 97)):
        chunk = words[start : start + 97]
        out += noise[: len(chunk)] if i % 5 == 3 else chunk
    return bytes(out)


def golden_plain(name):
    """The input behind an archive in testdata/golden, as tests/golden.rs makes it."""
    name = name.removesuffix(".ppmo").removesuffix(".parallel").removeprefix("v2-")
    fixed = {
        "empty": b"",
        "one-byte": b"X",
        "seven-bytes": b"abcabca",
        "nine-bytes": b"abcabcabc",
    }
    if name in fixed:
        return fixed[name]
    kind, length = name.split("-")[:2]
    length = int(length)
    if kind == "zeros":
        return bytes(length)
    return {"text": golden_text, "noise": golden_noise, "mixed": golden_mixed}[kind](length)


def check_golden(folder):
    files = sorted(folder.glob("*.ppmo"))
    assert files, f"no archives in {folder}"
    for file in files:
        assert decode(file.read_bytes()) == golden_plain(file.name), f"{file.name}: wrong"
    return len(files)


def main(arguments):
    if len(arguments) == 2:
        try:
            plain = decode(Path(arguments[0]).read_bytes())
        except Refused as error:
            print(f"refused: {error}", file=sys.stderr)
            return 1
        Path(arguments[1]).write_bytes(plain)
        return 0
    if arguments:
        print(__doc__, file=sys.stderr)
        return 2
    testdata = Path(__file__).resolve().parent.parent / "testdata"
    print(f"vectors: {check_vectors(testdata / 'vectors')} passed")
    print(f"golden:  {check_golden(testdata / 'golden')} passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
