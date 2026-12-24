#!/usr/bin/env python3
"""Dump the structure of a GIF and, on request, its frames as ASCII art.

The station's screen fonts and animations are GIF files (25x16 pixels for the
animations, one glyph per frame for the fonts). This prints what a decoder has
to handle: the logical screen, the palette, and per frame its position, size,
delay, disposal method and transparency. Frames are shown decoded but not
composited: what a frame covers is what it holds.

usage: python3 -I gifdump.py [--art N] [--frames N] <file.gif>
  --art N     ASCII art of the first N frames (luminance ramp; '.' is dark)
  --frames N  list at most N frames (all by default)
"""

import struct
import sys


def lzw(data, min_code_size):
    clear, end = 1 << min_code_size, (1 << min_code_size) + 1
    size = min_code_size + 1
    table = {i: [i] for i in range(1 << min_code_size)}
    nxt = end + 1
    out, buf, nbits, prev, p = [], 0, 0, None, 0
    while p < len(data) or nbits >= size:
        while nbits < size and p < len(data):
            buf |= data[p] << nbits
            nbits += 8
            p += 1
        if nbits < size:
            break
        code = buf & ((1 << size) - 1)
        buf >>= size
        nbits -= size
        if code == clear:
            size, table, nxt, prev = min_code_size + 1, {i: [i] for i in range(clear)}, end + 1, None
            continue
        if code == end:
            break
        if code in table:
            entry = table[code]
        else:
            entry = table[prev] + [table[prev][0]]
        out += entry
        if prev is not None and nxt < 4096:
            table[nxt] = table[prev] + [entry[0]]
            nxt += 1
            if nxt == (1 << size) and size < 12:
                size += 1
        prev = code
    return out


def parse(path):
    d = open(path, "rb").read()
    w, h, flags = struct.unpack("<HHB", d[6:11])
    gct = 2 ** ((flags & 7) + 1) if flags & 0x80 else 0
    palette = [tuple(d[13 + i:16 + i]) for i in range(0, 3 * gct, 3)]
    p = 13 + 3 * gct
    frames, loop, gce = [], None, None
    while p < len(d) and d[p] != 0x3B:
        b = d[p]
        if b == 0x21:
            label, p = d[p + 1], p + 2
            blocks = []
            while d[p]:
                s = d[p]
                blocks.append(d[p + 1:p + 1 + s])
                p += 1 + s
            p += 1
            if label == 0xF9:
                g = blocks[0]
                gce = {
                    "disposal": g[0] >> 2 & 7,
                    "user_input": g[0] & 2,
                    "delay_ms": (g[1] | g[2] << 8) * 10,
                    "transparent": g[3] if g[0] & 1 else None,
                }
            elif label == 0xFF and blocks and blocks[0] == b"NETSCAPE2.0":
                loop = blocks[1][1] | blocks[1][2] << 8
            continue
        if b == 0x2C:
            left, top, iw, ih, f = struct.unpack("<HHHHB", d[p + 1:p + 10])
            p += 10
            lct = 2 ** ((f & 7) + 1) if f & 0x80 else 0
            local = [tuple(d[p + i:p + 3 + i]) for i in range(0, 3 * lct, 3)]
            p += 3 * lct
            mcs = d[p]
            p += 1
            data = bytearray()
            while d[p]:
                s = d[p]
                data += d[p + 1:p + 1 + s]
                p += 1 + s
            p += 1
            px = lzw(data, mcs)[: iw * ih]
            frames.append(
                {
                    "left": left,
                    "top": top,
                    "w": iw,
                    "h": ih,
                    "interlace": bool(f & 0x40),
                    "palette": local or palette,
                    "gce": gce,
                    "mcs": mcs,
                    "bytes": len(data),
                    "pixels": px,
                }
            )
            gce = None
            continue
        raise SystemExit(f"{path}: unexpected block {b:#x} at {p}")
    return {"w": w, "h": h, "flags": flags, "palette": palette, "loop": loop, "frames": frames}


RAMP = " .:-=+*#%@"


def art(frame, screen_w):
    rows = []
    pal, tr = frame["palette"], (frame["gce"] or {}).get("transparent")
    for y in range(frame["h"]):
        line = [" "] * screen_w
        for x in range(frame["w"]):
            i = frame["pixels"][y * frame["w"] + x]
            if i == tr or i >= len(pal):
                c = " "
            else:
                lum = max(pal[i])
                c = "." if lum < 16 else RAMP[min(9, lum * 10 // 256)]
            line[frame["left"] + x] = c
        rows.append("".join(line))
    return rows


def main():
    args, art_n, max_frames = sys.argv[1:], 0, None
    files = []
    while args:
        a = args.pop(0)
        if a == "--art":
            art_n = int(args.pop(0))
        elif a == "--frames":
            max_frames = int(args.pop(0))
        else:
            files.append(a)
    if len(files) != 1:
        raise SystemExit(__doc__)
    g = parse(files[0])
    print(
        f"logical {g['w']}x{g['h']}, gct {len(g['palette'])}, "
        f"loop {g['loop'] if g['loop'] is not None else 'once'}, frames {len(g['frames'])}"
    )
    total, delays, sizes, extras = 0, set(), set(), set()
    for n, f in enumerate(g["frames"]):
        gce = f["gce"] or {"disposal": 0, "delay_ms": 0, "transparent": None}
        total += gce["delay_ms"]
        delays.add(gce["delay_ms"])
        sizes.add((f["left"], f["top"], f["w"], f["h"]))
        extras.update(
            k for k, on in (("interlace", f["interlace"]), ("lct", f["palette"] is not g["palette"]))
            if on
        )
        if max_frames is None or n < max_frames:
            print(
                f"#{n:3d} at {f['left']},{f['top']} {f['w']}x{f['h']} delay {gce['delay_ms']} ms "
                f"disposal {gce['disposal']} transparent {gce['transparent']} mcs {f['mcs']} "
                f"bytes {f['bytes']} pixels {len(f['pixels'])}"
            )
    print(
        f"total {total} ms, delays {sorted(delays)}, frame rects {sorted(sizes)}, "
        f"extras {sorted(extras) or 'none'}"
    )
    pal = g["frames"][0]["palette"] if g["frames"] else g["palette"]
    print(f"palette of frame 0: {pal[:8]}{'...' if len(pal) > 8 else ''}")
    for n, f in enumerate(g["frames"][:art_n]):
        print(f"--- frame {n}")
        top = f["top"]
        for y, line in enumerate(art(f, g["w"])):
            print(f"{top + y:2d} {line}")


if __name__ == "__main__":
    main()
