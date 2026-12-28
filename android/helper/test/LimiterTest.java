import java.util.Arrays;

/** Ports of the upstream limiter tests (pcm_out.rs 716-843) plus the two design cases. */
final class LimiterTest {
    private static final short[] EMPTY = new short[0];

    static void register(Tests t) {
        t.add("neutral gain preserves every sample", LimiterTest::neutralGainPreservesEverySample);
        t.add("limiter anticipates stereo peak and recovers slowly",
                LimiterTest::limiterAnticipatesStereoPeakAndRecoversSlowly);
        t.add("lowering gain after peak preserves release even mid block",
                LimiterTest::loweringGainAfterPeakPreservesReleaseEvenMidBlock);
        t.add("changing gain before peak keeps the attack boundary",
                LimiterTest::changingGainBeforePeakKeepsTheAttackBoundary);
        t.add("short stream waits for lookahead but drains final peak",
                LimiterTest::shortStreamWaitsForLookaheadButDrainsFinalPeak);
        t.add("a quiet sine at plus twelve stays under the ceiling",
                LimiterTest::aQuietSineAtPlusTwelveStaysUnderTheCeiling);
        t.add("gain changes take effect at block boundaries",
                LimiterTest::gainChangesTakeEffectAtBlockBoundaries);
    }

    /** pcm_out.rs:740. At unity and below the limiter is a pipe, whatever the chunking. */
    private static void neutralGainPreservesEverySample() {
        short[] all = new short[65536];
        for (int i = 0; i < all.length; i++) {
            all[i] = (short) i;
        }
        for (float gain : new float[] {1f, 0.5f}) {
            // 0.5 would attenuate upstream; here it passes too, the design keeps volume in AudioTrack.
            Limiter limiter = new Limiter(48000, 2);
            Tests.eq(480, limiter.blockSamples());
            short[] out = new short[2048];
            int fed = 0;
            int at = 0;
            while (fed < all.length) {
                int n = Math.min(1000, all.length - fed);
                int took = limiter.process(Arrays.copyOfRange(all, fed, fed + n), n, out, gain,
                        fed + n == all.length);
                for (int i = 0; i < took; i++) {
                    Tests.eq((int) all[at + i], (int) out[i]);
                }
                at += took;
                fed += n;
            }
            Tests.eq(all.length, at);
        }
    }

    /** pcm_out.rs:754. The ramp starts at the gain, meets the next block's cap, holds it there. */
    private static void limiterAnticipatesStereoPeakAndRecoversSlowly() {
        int block = 48000 / 200;
        Limiter limiter = new Limiter(48000, 2);
        float gain = (float) Math.pow(10.0, 0.6);
        short[] right = {1000, Short.MIN_VALUE, 1000, 1000};
        short[] in = new short[4 * block * 2];
        for (int k = 0; k < 4; k++) {
            for (int f = 0; f < block; f++) {
                in[(k * block + f) * 2] = 1000;
                in[(k * block + f) * 2 + 1] = right[k];
            }
        }
        short[] one = new short[2];
        Tests.eq(2, limiter.process(in, in.length, one, gain, false));
        Tests.eq(3981, (int) one[0]);
        short[] ramp = new short[240];
        Tests.eq(240, limiter.process(EMPTY, 0, ramp, gain, false));
        int middle = ramp[238];
        Tests.check(middle > 1000 && middle < 3981, "release runs between unity and the gain");
        short[] probe = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, probe, gain, false));
        Tests.check(probe[0] > 891 && probe[0] < middle, "a partial block never replans");
        Tests.eq(236, limiter.process(EMPTY, 0, new short[236], gain, false));
        short[] peak = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, peak, gain, false));
        Tests.eq(-29204, (int) peak[1]);
        short[] tail = new short[72];
        Tests.eq(72, limiter.process(EMPTY, 0, tail, gain, false));
        Tests.eq(891, (int) tail[0]);
        // The count stops at the block border; the next probes pin the border exactly.
        Tests.eq(406, limiter.process(EMPTY, 0, new short[406], gain, false));
        short[] released = new short[480];
        Tests.eq(480, limiter.process(EMPTY, 0, released, gain, false));
        Tests.eq(891, (int) released[0]);
        Tests.eq(1045, (int) released[478]); // level(239) = 1.045: the ~100 ms release after the peak
    }

    /** pcm_out.rs:786. A lower gain joins at the next border, the release keeps its slope. */
    private static void loweringGainAfterPeakPreservesReleaseEvenMidBlock() {
        int block = 48000 / 200;
        Limiter limiter = new Limiter(48000, 2);
        float peakGain = (float) Math.pow(10.0, 0.6);
        float midGain = (float) Math.pow(10.0, 0.55);
        float lowGain = (float) Math.pow(10.0, 0.5);
        short[] in = new short[3 * block * 2];
        in[0] = Short.MIN_VALUE;
        for (int i = 2; i < in.length; i++) {
            in[i] = 7000;
        }
        Tests.eq(2, limiter.process(in, in.length, new short[2], peakGain, false));
        Tests.eq(478, limiter.process(EMPTY, 0, new short[478], peakGain, false));
        short[] border = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, border, midGain, false));
        Tests.eq(6238, (int) border[0]);
        short[] half = new short[240];
        Tests.eq(240, limiter.process(EMPTY, 0, half, midGain, false));
        int halfway = half[238];
        Tests.check(halfway > 6238 && halfway < 7169, "the release climbs between start and end");
        short[] probe = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, probe, lowGain, false));
        Tests.check(probe[0] >= halfway && probe[0] <= halfway + 10,
                "a gain change mid block leaves the release slope alone");
    }

    /** pcm_out.rs:809. A louder gain mid block waits; the attack boundary stays put. */
    private static void changingGainBeforePeakKeepsTheAttackBoundary() {
        int block = 48000 / 200;
        Limiter limiter = new Limiter(48000, 2);
        float gain = (float) Math.pow(10.0, 0.55);
        float louder = (float) Math.pow(10.0, 0.6);
        short[] in = new short[3 * block * 2];
        for (int k = 0; k < 3; k++) {
            for (int f = 0; f < block; f++) {
                in[(k * block + f) * 2] = 1000;
                in[(k * block + f) * 2 + 1] = k == 1 ? Short.MIN_VALUE : 1000;
            }
        }
        short[] head = new short[128];
        Tests.eq(128, limiter.process(in, in.length, head, gain, false));
        Tests.eq(3548, (int) head[0]);
        short[] probe = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, probe, louder, false));
        Tests.check(probe[0] > 2800, "the level at frame 64 stays above 2.8 despite the new gain");
        Tests.eq(350, limiter.process(EMPTY, 0, new short[350], louder, false));
        short[] peak = new short[2];
        Tests.eq(2, limiter.process(EMPTY, 0, peak, louder, false));
        Tests.eq(-29204, (int) peak[1]);
    }

    /** pcm_out.rs:833. A short stream holds back for the lookahead, then drains on its own peak. */
    private static void shortStreamWaitsForLookaheadButDrainsFinalPeak() {
        Tests.eq(480, new Limiter(48000, 2).blockSamples());
        try {
            new Limiter(0, 2);
            Tests.check(false, "a zero rate is rejected");
        } catch (IllegalArgumentException e) {
            Tests.eq("sampleRate 0", e.getMessage());
        }
        try {
            new Limiter(48000, 0);
            Tests.check(false, "zero channels are rejected");
        } catch (IllegalArgumentException e) {
            Tests.eq("channels 0", e.getMessage());
        }
        Limiter limiter = new Limiter(48000, 2);
        short[] in = {Short.MAX_VALUE, 0};
        Tests.eq(0, limiter.process(in, in.length, new short[480], 4f, false));
        short[] out = new short[480];
        Tests.eq(2, limiter.process(EMPTY, 0, out, 4f, true));
        Tests.check(Math.abs(out[0] - 29204) <= 1, "the final peak lands on the ceiling");
        Tests.eq(0, (int) out[1]);
        // eof is sticky: reset() must clear it, or the next feed drains without the lookahead.
        limiter.reset();
        short[] block = new short[480];
        Arrays.fill(block, (short) 1000);
        Tests.eq(0, limiter.process(block, block.length, new short[480], 4f, false));
        limiter.reset();
        Tests.eq(0, limiter.process(in, in.length, new short[480], 4f, false));
        Tests.eq(2, limiter.process(EMPTY, 0, out, 4f, true));
        Tests.check(Math.abs(out[0] - 29204) <= 1, "reset left no stale queue or eof behind");
        // After unity the envelope is fresh: the first-block rule applies again.
        Limiter quiet = new Limiter(48000, 2);
        short[] pass = {100, -50, 300, -4};
        short[] back = new short[4];
        Tests.eq(4, quiet.process(pass, pass.length, back, 1f, false));
        for (int i = 0; i < pass.length; i++) {
            Tests.eq((int) pass[i], (int) back[i]);
        }
        Tests.eq(0, quiet.process(block, block.length, new short[480], 4f, false));
    }

    /** The design case: a -20 dBFS sine boosted by +12 dB stays linear and far under the ceiling. */
    private static void aQuietSineAtPlusTwelveStaysUnderTheCeiling() {
        int rate = 22050;
        Tests.eq(110, new Limiter(rate, 1).blockSamples());
        Limiter limiter = new Limiter(rate, 1);
        float gain = (float) Math.pow(10.0, 12.0 / 20.0);
        short[] in = new short[rate];
        for (int i = 0; i < in.length; i++) {
            in[i] = (short) Math.round(3276 * Math.sin(2 * Math.PI * 440 * i / rate)); // about -20 dBFS
        }
        short[] out = new short[2048];
        int fed = 0;
        int at = 0;
        while (fed < in.length) {
            int n = Math.min(997, in.length - fed);
            int took = limiter.process(Arrays.copyOfRange(in, fed, fed + n), n, out, gain,
                    fed + n == in.length);
            for (int i = 0; i < took; i++) {
                Tests.check(Math.abs(out[i]) <= Limiter.CEILING, "every sample stays under the ceiling");
                Tests.eq(scaleRef(in[at + i], gain), (int) out[i]);
            }
            at += took;
            fed += n;
        }
        Tests.eq(in.length, at);
        // A lone MIN engages the limiter in mono: the capped block is flat, the peak hits the ceiling.
        Limiter peaked = new Limiter(rate, 1);
        short[] hits = new short[10 * 110];
        Arrays.fill(hits, (short) 1000);
        int peakAt = 4 * 110 + 109; // the last frame of block 4
        hits[peakAt] = Short.MIN_VALUE;
        fed = 0;
        at = 0;
        while (fed < hits.length) {
            int n = Math.min(997, hits.length - fed);
            int took = peaked.process(Arrays.copyOfRange(hits, fed, fed + n), n, out, gain,
                    fed + n == hits.length);
            for (int i = 0; i < took; i++) {
                if (at + i == peakAt) {
                    Tests.eq(-29204, (int) out[i]);
                } else if (at + i == peakAt - 1 || at + i == peakAt + 1) {
                    Tests.eq(891, (int) out[i]); // the capped block holds the level, no dip
                }
            }
            at += took;
            fed += n;
        }
        Tests.eq(hits.length, at);
        // Odd stereo chunks: the dangling half frame waits, only whole frames ever leave.
        Limiter stereo = new Limiter(48000, 2);
        short[] wide = new short[4 * 240 * 2];
        Arrays.fill(wide, (short) 1000);
        fed = 0;
        at = 0;
        int[] feeds = {997, wide.length - 997};
        for (int f = 0; f < feeds.length; f++) {
            int took = stereo.process(Arrays.copyOfRange(wide, fed, fed + feeds[f]), feeds[f],
                    out, gain, f == feeds.length - 1);
            Tests.check(took % 2 == 0, "only whole frames leave a stereo stream");
            for (int i = 0; i < took; i++) {
                Tests.eq(scaleRef(wide[at + i], gain), (int) out[i]);
            }
            at += took;
            fed += feeds[f];
        }
        Tests.eq(wide.length, at);
    }

    /** Review focus 5: a gain passed between process calls joins at a block border, not mid block. */
    private static void gainChangesTakeEffectAtBlockBoundaries() {
        int block = 48000 / 200;
        Limiter limiter = new Limiter(48000, 2);
        short[] in = new short[5 * block * 2];
        for (int i = 0; i < in.length; i++) {
            in[i] = 1000;
        }
        float a = (float) Math.pow(10.0, 0.6);
        float b = (float) Math.pow(10.0, 0.3);
        float c = (float) Math.pow(10.0, 0.45);
        float d = (float) Math.pow(10.0, 0.2);
        short[] out = new short[block * 2];
        Tests.eq(block * 2, limiter.process(Arrays.copyOfRange(in, 0, 2 * block * 2),
                2 * block * 2, out, a, false));
        expectFlat(out, 3981);
        Tests.eq(block * 2, limiter.process(Arrays.copyOfRange(in, 2 * block * 2, 3 * block * 2),
                block * 2, out, b, false));
        expectFlat(out, 1995);
        short[] half = new short[200];
        Tests.eq(200, limiter.process(Arrays.copyOfRange(in, 3 * block * 2, 4 * block * 2),
                block * 2, half, c, false));
        // A raise joins through the ~100 ms release ramp from the previous end, never as a jump.
        expectRamp(half, 1995, 2012);
        // d arrives mid block and waits: the rest of the block keeps the c ramp.
        short[] rest = new short[280];
        Tests.eq(280, limiter.process(Arrays.copyOfRange(in, 4 * block * 2, in.length),
                block * 2, rest, d, false));
        expectRamp(rest, 2012, 2036);
        // A drop bites at once at the border: start = previous end capped by the new level.
        Tests.eq(block * 2, limiter.process(EMPTY, 0, out, d, true));
        expectFlat(out, 1584);
    }

    private static void expectFlat(short[] samples, int want) {
        for (int i = 0; i < samples.length; i++) {
            Tests.eq(want, (int) samples[i]);
        }
    }

    private static void expectRamp(short[] samples, int lo, int hi) {
        int prev = Integer.MIN_VALUE;
        for (int i = 0; i < samples.length; i++) {
            int v = samples[i];
            Tests.check(v >= lo && v <= hi, "sample inside the release ramp");
            Tests.check(v >= prev, "the ramp never falls");
            prev = v;
        }
    }

    /** The reference scaler: the same truncate-and-saturate the limiter must apply. */
    private static int scaleRef(short s, float gain) {
        int v = (int) (s * gain);
        return Math.max(Short.MIN_VALUE, Math.min(Short.MAX_VALUE, v));
    }
}
