import java.util.Arrays;

/**
 * The peak limiter of upstream pulsar's PCM writer (dump/pulsar-0.9.0, pulsar-media/pcm_out.rs),
 * free of android.* so it is tested on the host; upstream fixes 48 kHz stereo, here the rate and
 * the channel count come from the track. The limiter lets a track play louder than unity while
 * keeping every peak 1 dB under full scale: a block is planned one block ahead, the level attacks
 * at once and releases over about 100 ms, and a new gain joins at the next 5 ms block border.
 */
final class Limiter {
    /** Full scale minus 1 dB, the loudest sample the limiter ever emits. */
    static final int CEILING = 29204;

    private final int block;
    private final int channels;
    private short[] queue = new short[8192];
    private int head;
    private int size;
    private float start;
    private float end;
    private int offset;
    private boolean planned;
    private boolean eof;

    Limiter(int sampleRate, int channels) {
        if (sampleRate < 1) {
            throw new IllegalArgumentException("sampleRate " + sampleRate);
        }
        if (channels < 1) {
            throw new IllegalArgumentException("channels " + channels);
        }
        block = Math.max(1, sampleRate / 200);
        this.channels = channels;
    }

    /** Interleaved samples of one 5 ms block. */
    int blockSamples() {
        return block * channels;
    }

    /**
     * Queues count interleaved samples and emits into out, from zero, whatever may be taken
     * under the limiter; returns the number of samples written. Above unity nothing leaves
     * before the next block is in hand (or endOfStream); at unity and below samples pass as
     * they came, because the track volume lives in AudioTrack, not here. endOfStream is sticky
     * until reset(): a feed after it skips the lookahead, so call reset() before the next
     * track. The caller paces count against out: the queue grows to the largest single feed
     * plus the lookahead and never shrinks.
     */
    int process(short[] in, int count, short[] out, float gain, boolean endOfStream) {
        append(in, count);
        eof |= endOfStream;
        int written = 0;
        while (true) {
            int n = Math.min(writable(gain), (out.length - written) / channels);
            if (n == 0) {
                return written;
            }
            if (gain > 1f) {
                plan(gain);
                for (int f = 0; f < n; f++) {
                    float level = level(offset + f);
                    for (int c = 0; c < channels; c++) {
                        out[written++] = scale(queue[head++], level);
                    }
                }
                offset = (offset + n) % block;
                planned = offset != 0;
            } else {
                for (int i = 0; i < n * channels; i++) {
                    out[written++] = queue[head++];
                }
                start = 0f;
                end = 0f;
                offset = 0;
                planned = false;
            }
            size -= n * channels;
            if (size == 0) {
                head = 0;
            }
        }
    }

    /** Drops the queued samples and the envelope: the next block plans like a first one. */
    void reset() {
        head = 0;
        size = 0;
        start = 0f;
        end = 0f;
        offset = 0;
        planned = false;
        eof = false;
    }

    /** Frames the caller may take now: all of them at unity and below, else one planned block. */
    private int writable(float gain) {
        int frames = size / channels;
        if (gain <= 1f) {
            return frames;
        }
        int remaining = block - offset;
        if (!eof && frames < remaining + block) {
            return 0;
        }
        return Math.min(frames, remaining);
    }

    private void plan(float gain) {
        // Replanning a partial block would pull the next block's peak into this one and cut the
        // release; a changed gain waits for the next border instead (upstream pcm_out.rs:123).
        if (planned) {
            return;
        }
        float current = blockLimit(0, gain);
        float next = blockLimit(1, gain);
        // The first block starts at the safe level; later ones never jump above the previous end.
        start = end == 0f ? current : Math.min(end, current);
        // Attack at once, release by 5% per block, never above either block's safe level.
        end = Math.min(Math.min(start + (gain - start) * 0.05f, current), next);
        planned = true;
    }

    /** The gain capped by the peak of block `index` counted from the queue head, all channels. */
    private float blockLimit(int index, float gain) {
        int peak = 0;
        int from = index * block * channels;
        int limit = Math.min(from + block * channels, size / channels * channels);
        for (int i = from; i < limit; i++) {
            int a = queue[head + i];
            if (a < 0) {
                a = -a;
            }
            if (a > peak) {
                peak = a;
            }
        }
        return Math.min(gain, (float) CEILING / Math.max(peak, 1));
    }

    private float level(int frame) {
        return start + (end - start) * (frame / (float) block);
    }

    /** What Rust's `(sample as f32 * gain) as i16` does: truncate toward zero, saturate. */
    private static short scale(short sample, float gain) {
        int v = (int) (sample * gain);
        if (v > Short.MAX_VALUE) {
            v = Short.MAX_VALUE;
        }
        if (v < Short.MIN_VALUE) {
            v = Short.MIN_VALUE;
        }
        return (short) v;
    }

    private void append(short[] in, int count) {
        if (count <= 0) {
            return;
        }
        if (head + size + count > queue.length) {
            if (head > 0) {
                System.arraycopy(queue, head, queue, 0, size);
                head = 0;
            }
            if (size + count > queue.length) {
                queue = Arrays.copyOf(queue, Math.max(size + count, queue.length * 2));
            }
        }
        System.arraycopy(in, 0, queue, head + size, count);
        size += count;
    }
}
