import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaDataSource;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.os.SystemClock;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.ShortBuffer;
import java.util.concurrent.Executor;
import java.util.function.Consumer;

/**
 * The backend for answers with a gain above 0 dB: MediaPlayer cannot amplify and this firmware's
 * audio effects crash (docs/max.md, "Звук"), so the answer MP3 is fetched whole, decoded with
 * MediaCodec, run through the {@link Limiter} and played via AudioTrack from one worker thread.
 */
final class PcmBackend implements PlayerCore.Backend {
    private static final int CONNECT_MS = 2000;
    private static final int READ_MS = 15000;
    private static final int MAX_BYTES = 8 << 20;
    private static final int BUFFER_MS = 200;
    private static final int PAD_MS = 200;
    private static final int CHUNK_MS = 40;

    private final Executor main;
    private final Consumer<String> log;

    PcmBackend(Executor main, Consumer<String> log) {
        this.main = main;
        this.log = log;
    }

    @Override
    public PlayerCore.Playback prepare(String url, float gain, PlayerCore.Listener listener)
            throws IOException {
        Session s = new Session(url, gain, listener);
        new Thread(s::run, "pcm").start();
        return s;
    }

    private final class Session implements PlayerCore.Playback {
        private final String url;
        private final PlayerCore.Listener listener;
        private final Object lock = new Object();
        // The core puts the boost's minus half into the gain; the plus half is the multiplier.
        volatile float gain;
        volatile float boostMult = 1f;
        volatile boolean started;
        volatile boolean paused;
        volatile boolean released;
        /** Set by the worker; the core's thread flushes it so a blocked write lets go. */
        volatile AudioTrack track;
        /** The worker's fetch in progress; release() disconnects it so the thread does not linger. */
        volatile HttpURLConnection connection;
        volatile int rate;
        volatile int channels = 1;
        /** Frames the track has accepted, pad included; written only by the worker. */
        volatile long totalFrames;
        volatile int duration = -1;
        // Listener dispatches run on the core's thread, so plain flags keep each call to once.
        boolean preparedSent;
        boolean completedSent;
        boolean errorSent;

        Session(String url, float gain, PlayerCore.Listener listener) {
            this.url = url;
            this.gain = gain;
            this.listener = listener;
        }

        /** Runs r on the core's thread, dropped once the session is released. */
        private void post(Runnable r) {
            main.execute(() -> {
                if (!released) {
                    r.run();
                }
            });
        }

        private void prepared() {
            post(() -> {
                if (!preparedSent) {
                    preparedSent = true;
                    listener.prepared();
                }
            });
        }

        private void completed() {
            post(() -> {
                if (!completedSent) {
                    completedSent = true;
                    listener.completed();
                }
            });
        }

        private void fail(String reason) {
            post(() -> {
                if (!errorSent) {
                    errorSent = true;
                    // The core logs the reason at the listener: one line per failure.
                    listener.error(reason);
                }
            });
        }

        void run() {
            MediaCodec codec = null;
            MediaExtractor extractor = null;
            try {
                byte[] mp3 = fetch();
                if (released) {
                    return;
                }
                extractor = new MediaExtractor();
                extractor.setDataSource(new MediaDataSource() {
                    @Override
                    public int readAt(long position, byte[] buffer, int offset, int size) {
                        if (position >= mp3.length) {
                            return -1;
                        }
                        int n = Math.min(size, mp3.length - (int) position);
                        System.arraycopy(mp3, (int) position, buffer, offset, n);
                        return n;
                    }

                    @Override
                    public long getSize() {
                        return mp3.length;
                    }

                    @Override
                    public void close() {
                    }
                });
                MediaFormat in = extractor.getTrackFormat(0);
                String mime = in.getString(MediaFormat.KEY_MIME);
                long durationUs = in.containsKey(MediaFormat.KEY_DURATION)
                        ? in.getLong(MediaFormat.KEY_DURATION) : -1;
                extractor.selectTrack(0);
                codec = MediaCodec.createDecoderByType(mime);
                codec.configure(in, null, null, 0);
                codec.start();
                feed(codec, extractor, mp3, durationUs);
            } catch (Throwable e) {
                fail("pcm: " + e);
            } finally {
                synchronized (lock) {
                    // Under the lock the core's onTrack cannot call a track being released.
                    AudioTrack t = track;
                    track = null;
                    if (t != null) {
                        t.release();
                    }
                }
                if (codec != null) {
                    codec.release();
                }
                if (extractor != null) {
                    extractor.release();
                }
            }
        }

        /** The whole MP3; more than 8 MiB is refused so the heap stays bounded. */
        private byte[] fetch() throws IOException {
            HttpURLConnection c = (HttpURLConnection) new URL(url).openConnection();
            connection = c;
            // A release that landed before this line had nothing to disconnect: stop here.
            if (released) {
                throw new IOException("released");
            }
            try {
                c.setConnectTimeout(CONNECT_MS);
                c.setReadTimeout(READ_MS);
                c.setRequestMethod("GET");
                int code = c.getResponseCode();
                if (code < 200 || code > 299) {
                    throw new IOException("HTTP " + code);
                }
                InputStream in = c.getInputStream();
                try {
                    ByteArrayOutputStream body = new ByteArrayOutputStream();
                    byte[] buf = new byte[8192];
                    int n;
                    while ((n = in.read(buf)) != -1) {
                        if (body.size() + n > MAX_BYTES) {
                            throw new IOException("answer larger than 8 MiB");
                        }
                        body.write(buf, 0, n);
                    }
                    return body.toByteArray();
                } finally {
                    in.close();
                }
            } finally {
                connection = null;
                c.disconnect();
            }
        }

        private void feed(MediaCodec codec, MediaExtractor extractor, byte[] mp3, long durationUs) {
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            Limiter limiter = null;
            short[] chunkIn = null;
            short[] chunkOut = null;
            short[] pending = new short[0];
            int pPos = 0;
            boolean inputEos = false;
            boolean decoderEos = false;
            boolean ended = false;
            boolean needFormat = true;

            while (true) {
                if (released) {
                    return;
                }
                boolean canFeed = started && !paused;

                if (canFeed && pPos < pending.length) {
                    // Small chunks so a pause or a new gain is picked up between steps.
                    // The channel gain lives in the track volume already; the limiter sees
                    // only the boost multiplier.
                    float g = boostMult;
                    int n = Math.min(chunkIn.length, pending.length - pPos);
                    System.arraycopy(pending, pPos, chunkIn, 0, n);
                    boolean last = decoderEos && pPos + n >= pending.length;
                    int got = limiter.process(chunkIn, n, chunkOut, g, last);
                    if (got > 0 && !write(chunkOut, got)) {
                        return;
                    }
                    pPos += n;
                    if (last) {
                        ended = true;
                    }
                    continue;
                }
                if (canFeed && decoderEos && !ended) {
                    // The decoder's last buffer was empty: the limiter still waits for its end.
                    int got = limiter.process(chunkIn, 0, chunkOut, boostMult, true);
                    if (got > 0 && !write(chunkOut, got)) {
                        return;
                    }
                    ended = true;
                    continue;
                }
                if (canFeed && ended) {
                    complete(track);
                    return;
                }
                if (!canFeed && !needFormat) {
                    // Holding: the decoder's own buffers back it up, so memory stays bounded.
                    awaitPlayable();
                    continue;
                }
                if (!inputEos) {
                    int idx = codec.dequeueInputBuffer(10_000);
                    if (idx >= 0) {
                        ByteBuffer buf = codec.getInputBuffer(idx);
                        int n = extractor.readSampleData(buf, 0);
                        if (n < 0) {
                            codec.queueInputBuffer(idx, 0, 0, 0,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                            inputEos = true;
                        } else {
                            codec.queueInputBuffer(idx, 0, n, extractor.getSampleTime(), 0);
                            extractor.advance();
                        }
                    }
                }
                int out = codec.dequeueOutputBuffer(info, 10_000);
                if (out >= 0) {
                    if (needFormat) {
                        limiter = init(codec, durationUs, mp3);
                        if (released) {
                            return;
                        }
                        chunkIn = new short[rate * channels * CHUNK_MS / 1000];
                        chunkOut = new short[chunkIn.length + 2 * limiter.blockSamples()];
                        needFormat = false;
                    }
                    ByteBuffer buf = codec.getOutputBuffer(out);
                    buf.position(info.offset);
                    buf.limit(info.offset + info.size);
                    ShortBuffer sb = buf.order(ByteOrder.nativeOrder()).asShortBuffer();
                    pending = new short[sb.remaining()];
                    sb.get(pending);
                    pPos = 0;
                    codec.releaseOutputBuffer(out, false);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                        decoderEos = true;
                    }
                }
                // INFO_OUTPUT_FORMAT_CHANGED and TRY_AGAIN need nothing: the format is read
                // from the output at the first buffer, the loop just comes back.
            }
        }

        /** Builds the track and the limiter from the decoder's output format; posts prepared. */
        private Limiter init(MediaCodec codec, long durationUs, byte[] mp3) {
            MediaFormat f = codec.getOutputFormat();
            rate = f.getInteger(MediaFormat.KEY_SAMPLE_RATE);
            channels = f.getInteger(MediaFormat.KEY_CHANNEL_COUNT);
            if (durationUs > 0) {
                duration = (int) Math.min(Integer.MAX_VALUE, durationUs / 1000);
            } else {
                long ms = Mp3Length.of(mp3);
                duration = ms > 0 ? (int) Math.min(Integer.MAX_VALUE, ms) : -1;
            }
            // shortcut: HA answers are mono; a multichannel answer cannot be framed by a stereo
            // mask at all (the sound would garble and the head would reach the total early) —
            // it fails the answer; upgrade to an index mask if one ever shows up
            if (channels > 2) {
                throw new IllegalStateException(channels + " channels");
            }
            int mask = channels == 1
                    ? AudioFormat.CHANNEL_OUT_MONO : AudioFormat.CHANNEL_OUT_STEREO;
            int minBytes = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT);
            AudioTrack t = new AudioTrack.Builder()
                    .setAudioAttributes(new AudioAttributes.Builder()
                            .setUsage(AudioAttributes.USAGE_MEDIA)
                            .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                            .build())
                    .setAudioFormat(new AudioFormat.Builder()
                            .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                            .setSampleRate(rate)
                            .setChannelMask(mask)
                            .build())
                    .setBufferSizeInBytes(Math.max(minBytes, rate * channels * 2 * BUFFER_MS / 1000))
                    .build();
            t.setVolume(gain);
            track = t;
            prepared();
            return new Limiter(rate, channels);
        }

        /** Blocking writes; false once released (a paused or flushed track answers early). */
        private boolean write(short[] samples, int count) {
            AudioTrack t = track;
            int off = 0;
            while (off < count) {
                if (released) {
                    return false;
                }
                int n = t.write(samples, off, count - off, AudioTrack.WRITE_BLOCKING);
                if (n < 0 && paused && !released) {
                    // A blocking write on a paused track «may return a short transfer count»,
                    // but this firmware may instead answer with an error code: treat it as
                    // paused and hold.
                    awaitPlayable();
                    continue;
                }
                if (n < 0) {
                    throw new IllegalStateException("AudioTrack.write " + n);
                }
                off += n;
                if (off < count) {
                    awaitPlayable();
                }
            }
            totalFrames += count / channels;
            return true;
        }

        /**
         * The mixer leads the speaker by ~136 ms (docs/max.md), so a release at the decoder's end
         * would cut the tail: pad 200 ms of silence, then wait until the mixer has taken every
         * frame, pad included, before the completion goes out.
         */
        private void complete(AudioTrack t) {
            short[] pad = new short[rate * channels * PAD_MS / 1000];
            if (!write(pad, pad.length)) {
                return;
            }
            long total = totalFrames;
            // The deadline is a safety net for a stuck mixer, not a clock: a pause holds the
            // tail and restarts it, so a resumed answer still gets its full wait back.
            long timeout = duration > 0 ? duration + 10_000L : 600_000L;
            long deadline = SystemClock.elapsedRealtime() + timeout;
            while (!released) {
                if (!started || paused) {
                    awaitPlayable();
                    deadline = SystemClock.elapsedRealtime() + timeout;
                    continue;
                }
                long head = t.getPlaybackHeadPosition() & 0xFFFFFFFFL;
                if (head >= total || SystemClock.elapsedRealtime() >= deadline) {
                    break;
                }
                SystemClock.sleep(20);
            }
            completed();
        }

        private void awaitPlayable() {
            synchronized (lock) {
                while (!released && (!started || paused)) {
                    try {
                        lock.wait(250);
                    } catch (InterruptedException e) {
                        return;
                    }
                }
            }
        }

        /**
         * Runs the call on the track the worker built, under the lock its cleanup releases the
         * track with: a queued start/pause/gain that arrives after the cleanup finds no track
         * instead of calling a released one, which would take the helper process down.
         */
        private void onTrack(Consumer<AudioTrack> call) {
            synchronized (lock) {
                AudioTrack t = track;
                if (t != null) {
                    call.accept(t);
                }
            }
        }

        @Override
        public void start() {
            synchronized (lock) {
                started = true;
                paused = false;
                lock.notifyAll();
            }
            onTrack(AudioTrack::play);
        }

        @Override
        public void pause() {
            synchronized (lock) {
                paused = true;
                lock.notifyAll();
            }
            onTrack(AudioTrack::pause);
        }

        @Override
        public void setGain(float g) {
            gain = g;
            onTrack(t -> t.setVolume(g));
        }

        @Override
        public void setBoost(int mB) {
            // The minus is already in setGain; a plus is the multiplier.
            boostMult = mB > 0 ? (float) Math.pow(10, mB / 2000.0) : 1f;
        }

        @Override
        public void release() {
            synchronized (lock) {
                released = true;
                lock.notifyAll();
            }
            onTrack(t -> {
                // The worker may sit in a blocking write: this makes it come back at once.
                t.pause();
                t.flush();
            });
            HttpURLConnection c = connection;
            if (c != null) {
                c.disconnect();
            }
        }

        @Override
        public int durationMs() {
            return duration;
        }

        @Override
        public int positionMs() {
            synchronized (lock) {
                AudioTrack t = track;
                if (t == null || rate <= 0) {
                    return -1;
                }
                long head = t.getPlaybackHeadPosition() & 0xFFFFFFFFL;
                return (int) (Math.min(head, totalFrames) * 1000L / rate);
            }
        }
    }
}
