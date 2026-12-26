/**
 * The playing time of an MP3, counted frame by frame: what the player cannot tell of a
 * stream that comes without Content-Length and without a Xing header.
 */
final class Mp3Length {
    private static final int WINDOW = 65536;

    private static final int[][] RATES = {
            {11025, 12000, 8000}, // MPEG 2.5
            {0, 0, 0}, // reserved version
            {22050, 24000, 16000}, // MPEG 2
            {44100, 48000, 32000}, // MPEG 1
    };
    private static final int[] BITS_V1 = {32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320};
    private static final int[] BITS_V2 = {8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160};

    private Mp3Length() {
    }

    /** Milliseconds of Layer III audio; -1 when the bytes are not a clean MP3 stream. */
    static long of(byte[] data) {
        Frame first = firstFrame(data);
        if (first == null) {
            return -1;
        }
        long samples = 0;
        long junk = 0;
        int p = first.at;
        while (true) {
            Frame f = frameAt(data, p);
            if (f != null && f.matches(first) && p + f.size <= data.length) {
                samples += f.samples;
                p += f.size;
                continue;
            }
            Frame next = search(data, p + 1);
            if (next == null) {
                break;
            }
            junk += next.at - p;
            p = next.at;
        }
        if (junk * 20 > data.length) {
            return -1;
        }
        return samples * 1000L / first.rate;
    }

    /** The first frame at or after an ID3v2 tag, found by the same two-header search. */
    private static Frame firstFrame(byte[] data) {
        int start = 0;
        if (data.length >= 10 && data[0] == 'I' && data[1] == 'D' && data[2] == '3') {
            int body = (data[6] & 0x7F) << 21 | (data[7] & 0x7F) << 14 | (data[8] & 0x7F) << 7 | data[9] & 0x7F;
            start = 10 + body + ((data[5] & 0x10) != 0 ? 10 : 0);
            if (start > data.length) {
                return null;
            }
        }
        return search(data, start);
    }

    /** The first frame confirmed by a same-format header exactly one frame size later. */
    private static Frame search(byte[] data, int from) {
        int limit = Math.min(from + WINDOW, data.length - 3);
        for (int p = Math.max(from, 0); p < limit; p++) {
            Frame f = frameAt(data, p);
            if (f != null && p + f.size + 4 <= data.length) {
                Frame next = frameAt(data, p + f.size);
                if (next != null && next.matches(f)) {
                    return f;
                }
            }
        }
        return null;
    }

    private static Frame frameAt(byte[] data, int p) {
        if (p < 0 || p + 4 > data.length || data[p] != (byte) 0xFF || (data[p + 1] & 0xE0) != 0xE0) {
            return null;
        }
        int version = data[p + 1] >> 3 & 3;
        if (version == 1 || (data[p + 1] >> 1 & 3) != 1) { // reserved version or not Layer III
            return null;
        }
        int bitsIndex = data[p + 2] >> 4 & 15;
        int rateIndex = data[p + 2] >> 2 & 3;
        if (bitsIndex == 0 || bitsIndex == 15 || rateIndex == 3) {
            return null;
        }
        int rate = RATES[version][rateIndex];
        int kbps = (version == 3 ? BITS_V1 : BITS_V2)[bitsIndex - 1];
        int size = (version == 3 ? 144 : 72) * kbps * 1000 / rate + (data[p + 2] >> 1 & 1);
        return new Frame(p, size, version == 3 ? 1152 : 576, rate, version);
    }

    private static final class Frame {
        final int at;
        final int size;
        final int samples;
        final int rate;
        final int version;

        Frame(int at, int size, int samples, int rate, int version) {
            this.at = at;
            this.size = size;
            this.samples = samples;
            this.rate = rate;
            this.version = version;
        }

        boolean matches(Frame other) {
            return version == other.version && rate == other.rate;
        }
    }
}
