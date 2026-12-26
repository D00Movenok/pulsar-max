import java.io.ByteArrayOutputStream;
import java.io.IOException;

/** Tests of {@link Mp3Length} on hand-built streams: frame headers plus zero payload. */
final class Mp3LengthTest {
    static void register(Tests t) {
        t.add("three MPEG-1 frames are 72 ms", Mp3LengthTest::threeMpeg1Frames);
        t.add("id3v2 tags are skipped", Mp3LengthTest::id3v2TagsAreSkipped);
        t.add("two MPEG-2 frames are 48 ms", Mp3LengthTest::twoMpeg2Frames);
        t.add("padding makes a frame one byte longer", Mp3LengthTest::paddingAddsOneByte);
        t.add("vbr bitrate changes are counted", Mp3LengthTest::vbrBitratesAreCounted);
        t.add("a tag block after the last frame is counted", Mp3LengthTest::trailingTagIsCounted);
        t.add("a truncated last frame is not counted", Mp3LengthTest::truncatedLastFrameIsNotCounted);
        t.add("garbage between frames is skipped", Mp3LengthTest::garbageBetweenFramesIsSkipped);
        t.add("junk bytes between frames are skipped", Mp3LengthTest::junkBetweenFramesAreSkipped);
        t.add("no frame gives -1", Mp3LengthTest::noFrameGivesMinusOne);
        t.add("mostly garbage gives -1", Mp3LengthTest::mostlyGarbageGivesMinusOne);
        t.add("a false sync in the id3 body is not a frame", Mp3LengthTest::falseSyncInId3BodyIsNotAFrame);
    }

    private static void threeMpeg1Frames() {
        Tests.eq(72L, Mp3Length.of(frames48k(3)));
    }

    private static void id3v2TagsAreSkipped() {
        Tests.eq(72L, Mp3Length.of(cat(id3(0, false), frames48k(3))));
        Tests.eq(72L, Mp3Length.of(cat(id3(10, false), frames48k(3))));
        Tests.eq(72L, Mp3Length.of(cat(id3(10, true), frames48k(3))));
    }

    private static void twoMpeg2Frames() {
        Tests.eq(48L, Mp3Length.of(cat(frame(2, 1, 12, false), frame(2, 1, 12, false))));
    }

    private static void paddingAddsOneByte() {
        Tests.eq(385, frame(3, 1, 9, true).length);
        Tests.eq(72L, Mp3Length.of(cat(frame(3, 1, 9, true), frame(3, 1, 9, true), frame(3, 1, 9, true))));
    }

    private static void vbrBitratesAreCounted() {
        Tests.eq(72L, Mp3Length.of(cat(frame(3, 1, 14, false), frame(3, 1, 7, false), frame(3, 1, 7, false))));
    }

    private static void trailingTagIsCounted() {
        byte[] tag = new byte[128];
        tag[0] = 'T';
        tag[1] = 'A';
        tag[2] = 'G';
        Tests.eq(72L, Mp3Length.of(cat(frames48k(3), tag)));
    }

    private static void truncatedLastFrameIsNotCounted() {
        byte[] head = frame(3, 1, 9, false);
        byte[] tail = new byte[100];
        System.arraycopy(head, 0, tail, 0, 4);
        Tests.eq(72L, Mp3Length.of(cat(frames48k(3), tail)));
    }

    private static void garbageBetweenFramesIsSkipped() {
        Tests.eq(48L, Mp3Length.of(cat(frames48k(2), new byte[4096], frame(3, 1, 9, false))));
    }

    private static void junkBetweenFramesAreSkipped() {
        Tests.eq(120L, Mp3Length.of(cat(frames48k(2), new byte[2], frames48k(3))));
    }

    private static void noFrameGivesMinusOne() {
        Tests.eq(-1L, Mp3Length.of(new byte[1024]));
        Tests.eq(-1L, Mp3Length.of(wav()));
        Tests.eq(-1L, Mp3Length.of(new byte[0]));
    }

    private static void mostlyGarbageGivesMinusOne() {
        Tests.eq(-1L, Mp3Length.of(cat(new byte[4096], frame(3, 1, 9, false), new byte[4096])));
    }

    private static void falseSyncInId3BodyIsNotAFrame() {
        byte[] body = new byte[14];
        body[2] = (byte) 0xFF;
        body[3] = (byte) 0xFB;
        body[4] = (byte) 0x94; // a valid-looking MPEG-1 Layer III 48 kHz header start
        Tests.eq(48L, Mp3Length.of(cat(id3(14, false), body, frames48k(2))));
    }

    /** One Layer III frame: a valid header and zero payload of the frame's size. */
    static byte[] frame(int versionBits, int rateIndex, int bitsIndex, boolean padding) {
        int rate = RATES[versionBits][rateIndex];
        int kbps = (versionBits == 3 ? new int[] {32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320}
                : new int[] {8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160})[bitsIndex - 1];
        int size = (versionBits == 3 ? 144 : 72) * kbps * 1000 / rate + (padding ? 1 : 0);
        byte[] f = new byte[size];
        f[0] = (byte) 0xFF;
        f[1] = (byte) (0xE0 | versionBits << 3 | 2 | 1); // Layer III, not protected
        f[2] = (byte) (bitsIndex << 4 | rateIndex << 2 | (padding ? 2 : 0));
        return f;
    }

    static byte[] cat(byte[]... parts) {
        try {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            for (byte[] p : parts) {
                out.write(p);
            }
            return out.toByteArray();
        } catch (IOException e) {
            throw new AssertionError(e);
        }
    }

    /** n MPEG-1 Layer III frames of 48 kHz and 128 kbit/s: 384 bytes, 24 ms each. */
    static byte[] frames48k(int n) {
        byte[][] frames = new byte[n][];
        for (int i = 0; i < n; i++) {
            frames[i] = frame(3, 1, 9, false);
        }
        return cat(frames);
    }

    /** Bytes a WAV file starts with: never an MP3 frame. */
    static byte[] wav() {
        byte[] w = new byte[64];
        w[0] = 'R';
        w[1] = 'I';
        w[2] = 'F';
        w[3] = 'F';
        w[8] = 'W';
        w[9] = 'A';
        w[10] = 'V';
        w[11] = 'E';
        return w;
    }

    private static final int[][] RATES = {
            {11025, 12000, 8000}, // MPEG 2.5
            {0, 0, 0}, // reserved version
            {22050, 24000, 16000}, // MPEG 2
            {44100, 48000, 32000}, // MPEG 1
    };

    private static byte[] id3(int bodyBytes, boolean footer) {
        byte[] tag = new byte[10 + bodyBytes + (footer ? 10 : 0)];
        tag[0] = 'I';
        tag[1] = 'D';
        tag[2] = '3';
        tag[5] = (byte) (footer ? 0x10 : 0);
        tag[6] = (byte) (bodyBytes >> 21 & 0x7F);
        tag[7] = (byte) (bodyBytes >> 14 & 0x7F);
        tag[8] = (byte) (bodyBytes >> 7 & 0x7F);
        tag[9] = (byte) (bodyBytes & 0x7F);
        return tag;
    }
}
