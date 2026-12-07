"""normalize.py FROM TO [FROM TO ...] -- FILE... : replaces strings in recorded Bazel outputs (WP29 record.sh).

Text files (.json, .ndjson, .txt) are replaced as text. Binary files (.bin: varint-delimited protobuf messages, i.e.
`--output=streamed_proto` and `--build_event_binary_file`) are re-encoded: every length-delimited field that parses as
a message is walked recursively, every other one is treated as a string and replaced, and all lengths are rewritten.
Fields that are not length-delimited are copied byte for byte, so a file without matches is unchanged.
"""

import sys


def varint(b, i):
    v = 0
    shift = 0
    while True:
        if i >= len(b) or shift > 63:
            raise ValueError("varint")
        c = b[i]
        i += 1
        v |= (c & 0x7F) << shift
        if c < 0x80:
            return v, i
        shift += 7


def enc_varint(v):
    out = bytearray()
    while v >= 0x80:
        out.append((v & 0x7F) | 0x80)
        v >>= 7
    out.append(v)
    return bytes(out)


def parse_fields(b):
    """[(key_bytes, wt, value_bytes_or_raw)] or raise ValueError."""
    i = 0
    fields = []
    while i < len(b):
        start = i
        key, i = varint(b, i)
        field, wt = key >> 3, key & 7
        if field == 0:
            raise ValueError("field 0")
        keyb = b[start:i]
        if wt == 0:
            s = i
            _, i = varint(b, i)
            fields.append((keyb, wt, b[s:i]))
        elif wt == 1:
            if i + 8 > len(b):
                raise ValueError("i64")
            fields.append((keyb, wt, b[i:i + 8]))
            i += 8
        elif wt == 5:
            if i + 4 > len(b):
                raise ValueError("i32")
            fields.append((keyb, wt, b[i:i + 4]))
            i += 4
        elif wt == 2:
            n, i = varint(b, i)
            if i + n > len(b):
                raise ValueError("len")
            fields.append((keyb, wt, b[i:i + n]))
            i += n
        else:
            raise ValueError("wire type")
    return fields


def rewrite_msg(b, subs, depth=0):
    fields = parse_fields(b)
    out = bytearray()
    for keyb, wt, val in fields:
        out += keyb
        if wt != 2:
            out += val
            continue
        new = rewrite_len(val, subs, depth + 1)
        out += enc_varint(len(new)) + new
    return bytes(out)


def rewrite_len(val, subs, depth):
    if val and depth < 64:
        try:
            return rewrite_msg(val, subs, depth)
        except ValueError:
            pass
    for a, b in subs:
        val = val.replace(a, b)
    return val


def rewrite_stream(data, subs):
    i = 0
    out = bytearray()
    while i < len(data):
        n, j = varint(data, i)
        msg = data[j:j + n]
        if len(msg) != n:
            raise ValueError("truncated stream")
        new = rewrite_msg(msg, subs)
        out += enc_varint(len(new)) + new
        i = j + n
    return bytes(out)


def main(argv):
    sep = argv.index("--")
    pairs = argv[:sep]
    files = argv[sep + 1:]
    subs = sorted(((pairs[k].encode(), pairs[k + 1].encode()) for k in range(0, len(pairs), 2)),
                  key=lambda p: -len(p[0]))
    for f in files:
        with open(f, "rb") as fh:
            data = fh.read()
        if f.endswith(".bin"):
            new = rewrite_stream(data, subs)
        else:
            new = data
            for a, b in subs:
                new = new.replace(a, b)
        if new != data:
            with open(f, "wb") as fh:
                fh.write(new)


if __name__ == "__main__":
    main(sys.argv[1:])
