import java.io.IOException;
import java.io.Writer;
import java.util.Arrays;
import java.util.concurrent.Callable;
import java.util.concurrent.Executor;
import java.util.concurrent.RejectedExecutionException;
import java.util.function.Consumer;
import java.util.function.LongSupplier;

/**
 * The player protocol of docs/architecture.md, "Протокол помощников", free of android.* so it is
 * tested on the host. Single-threaded: commands and Listener calls must come from one thread.
 */
final class PlayerCore {
    interface Backend {
        /** Listener calls arrive later on the core's thread, never from inside prepare. */
        Playback prepare(String url, float gain, Listener listener) throws IOException;
    }

    interface Playback {
        void start();

        void pause();

        void setGain(float gain);

        /** The track's boost in millibels: the backend decides what the plus half means; may throw. */
        void setBoost(int mB);

        void release();

        /**
         * The track's length and where its playback is, in milliseconds; -1 when unknown; may
         * throw IllegalStateException.
         */
        int durationMs();

        int positionMs();
    }

    interface Listener {
        void prepared();

        void completed();

        void error(String reason);
    }

    interface Volume {
        int max();

        int index();

        void set(int index);
    }

    /** Downloads a track's bytes to measure its length; called off the main thread. */
    interface Fetcher {
        /** The bytes, or null when the track cannot be fetched whole. */
        byte[] fetch(String url) throws IOException;
    }

    private final Writer out;
    private final Consumer<String> log;
    private final Runnable exit;
    private final Fetcher fetcher;
    private final Executor worker;
    private final Executor main;
    private final Channel music;
    private final Channel announce;
    private Volume volume;
    private int volumeMax;
    private int reportedVolume = -1;

    /** {@code exit} ends the process and does not return. */
    PlayerCore(Writer out, Consumer<String> log, Runnable exit, Backend music, Backend announce,
            Backend pcm, Fetcher fetcher, Executor worker, Executor main) {
        this.out = out;
        this.log = log;
        this.exit = exit;
        this.fetcher = fetcher;
        this.worker = worker;
        this.main = main;
        this.music = new Channel("music", music, pcm);
        this.announce = new Channel("announce", announce, pcm);
    }

    void start(Callable<Volume> openVolume) {
        try {
            Volume v = openVolume.call();
            int max = v.max();
            if (max > 0) {
                volume = v;
                volumeMax = max;
            } else {
                log.accept("volume disabled: max " + max);
            }
        } catch (Exception e) {
            disableVolume(e);
        }
        emit("ready");
        reportVolume(false);
    }

    /** False once volume is unavailable. */
    boolean pollVolume() {
        reportVolume(false);
        return volume != null;
    }

    void pollPosition() {
        music.pollPosition();
        announce.pollPosition();
    }

    void command(String line) {
        String[] f = line.split("\t", -1);
        String cmd = f[0];
        Channel ch = f.length > 1 ? channel(f[1]) : null;
        if (cmd.equals("play") && f.length >= 4 && !f[1].isEmpty() && channel(f[2]) != null) {
            channel(f[2]).play(f[1], Arrays.copyOfRange(f, 3, f.length), false);
        } else if (cmd.equals("pcm") && f.length >= 4 && !f[1].isEmpty() && channel(f[2]) != null) {
            channel(f[2]).play(f[1], Arrays.copyOfRange(f, 3, f.length), true);
        } else if (cmd.equals("cue") && f.length >= 4 && !f[1].isEmpty() && channel(f[2]) != null) {
            Channel c = channel(f[2]);
            if (c.id != null) {
                emit("done\t" + f[1] + "\t1");
            } else {
                c.play(f[1], Arrays.copyOfRange(f, 3, f.length), false);
            }
        } else if (cmd.equals("pause") && f.length == 2 && ch != null) {
            ch.pause();
        } else if (cmd.equals("resume") && f.length == 2 && ch != null) {
            ch.resume();
        } else if (cmd.equals("stop") && f.length == 2 && ch != null) {
            ch.stop();
        } else if (cmd.equals("gain") && f.length == 3 && ch != null && isUnit(f[2])) {
            ch.setGain(Float.parseFloat(f[2]));
        } else if (cmd.equals("boost") && f.length == 4 && ch != null && isInt(f[3])) {
            ch.boost(f[2], Integer.parseInt(f[3]));
        } else if (cmd.equals("volume") && f.length == 2 && isUnit(f[1])) {
            setVolume(Float.parseFloat(f[1]), line);
        } else {
            log.accept("bad command: " + line);
        }
    }

    void shutdown() {
        music.stop();
        announce.stop();
        exit.run();
    }

    private Channel channel(String name) {
        return name.equals(music.name) ? music : name.equals(announce.name) ? announce : null;
    }

    private static boolean isUnit(String s) {
        try {
            float v = Float.parseFloat(s);
            return v >= 0f && v <= 1f;
        } catch (NumberFormatException e) {
            return false;
        }
    }

    private static boolean isInt(String s) {
        try {
            Integer.parseInt(s);
            return true;
        } catch (NumberFormatException e) {
            return false;
        }
    }

    private void setVolume(float level, String line) {
        if (volume == null) {
            log.accept("volume unavailable, ignored: " + line);
            return;
        }
        try {
            volume.set(Math.round(level * volumeMax));
        } catch (RuntimeException e) {
            disableVolume(e);
            return;
        }
        // The daemon waits for this answer to tell its own request from a knob turn.
        reportVolume(true);
    }

    private void reportVolume(boolean always) {
        if (volume == null) {
            return;
        }
        int index;
        try {
            index = volume.index();
        } catch (RuntimeException e) {
            disableVolume(e);
            return;
        }
        if (always || index != reportedVolume) {
            reportedVolume = index;
            emit("volume\t" + index + "\t" + volumeMax);
        }
    }

    // Volume is optional: a failing IAudioService must not take playback down.
    private void disableVolume(Exception e) {
        volume = null;
        log.accept("volume disabled: " + e);
    }

    private void emit(String line) {
        try {
            out.write(line);
            out.write('\n');
            out.flush();
        } catch (IOException e) {
            music.release();
            announce.release();
            exit.run();
        }
    }

    private final class Channel {
        final String name;
        private final Backend backend;
        private final Backend pcm;
        private float gain = 1f;
        private String state = "idle";
        private Track track;
        private boolean paused;
        private String id;
        private String[] urls;
        private boolean viaPcm;
        private int next;
        private int reportedPosition = -1;
        private boolean lengthSent;

        Channel(String name, Backend backend, Backend pcm) {
            this.name = name;
            this.backend = backend;
            this.pcm = pcm;
        }

        void play(String playId, String[] playUrls, boolean viaPcm) {
            if (id != null) {
                release();
                emit("done\t" + id + "\t0");
            }
            id = playId;
            urls = playUrls;
            this.viaPcm = viaPcm;
            next = 0;
            paused = false;
            reportedPosition = -1;
            lengthSent = false;
            playNext();
        }

        void pause() {
            if (track == null || paused) {
                return;
            }
            paused = true;
            if (track.isPrepared) {
                track.playback.pause();
            }
            setState("paused");
        }

        void resume() {
            if (track == null || !paused) {
                return;
            }
            paused = false;
            if (track.isPrepared) {
                track.playback.start();
                setState("playing");
            } else {
                setState("loading");
            }
        }

        void stop() {
            if (id != null) {
                finish(false);
            }
        }

        void setGain(float g) {
            gain = g;
            if (track != null) {
                // Mute and unmute resend the channel gain: a boosted track keeps its factor.
                track.playback.setGain(track.boosted(g));
            }
        }

        /** The answer gain for the track with this id; a track with another id, or no track, ignores it. */
        void boost(String playId, int mb) {
            if (track == null || id == null || !id.equals(playId)) {
                return;
            }
            track.boost = Math.max(-1200, Math.min(1200, mb));
            if (track.isPrepared) {
                track.applyBoost();
            }
        }

        void release() {
            if (track != null) {
                track.playback.release();
                track = null;
            }
        }

        void pollPosition() {
            if (!state.equals("playing") || paused || track == null || !track.isPrepared) {
                return;
            }
            int ms;
            try {
                ms = track.playback.positionMs();
            } catch (RuntimeException e) {
                log.accept(name + ": position: " + e);
                return;
            }
            if (ms >= 0 && ms != reportedPosition) {
                reportedPosition = ms;
                emit("position\t" + name + "\t" + id + "\t" + ms);
            }
        }

        private void reportDuration() {
            int ms;
            try {
                ms = track.playback.durationMs();
            } catch (RuntimeException e) {
                log.accept(name + ": duration: " + e);
                return;
            }
            if (ms > 0) {
                lengthSent = true;
                emit("duration\t" + name + "\t" + id + "\t" + ms);
            } else {
                measureLength(track);
            }
        }

        // Android's player cannot learn this stream's length — no Content-Length, no Xing header —
        // so the helper counts the frames itself.
        private void measureLength(Track t) {
            if (fetcher == null || t.url == null || !t.url.startsWith("http")) {
                return;
            }
            try {
                worker.execute(() -> main.execute(() -> gotLength(t, fetch(t.url))));
            } catch (RejectedExecutionException e) {
                // ignored: shutdown may refuse the task, the answer goes by the fallback
            }
        }

        /** The bytes, or null when the fetch fails. */
        private byte[] fetch(String url) {
            try {
                return fetcher.fetch(url);
            } catch (IOException e) {
                return null;
            }
        }

        private void gotLength(Track t, byte[] bytes) {
            if (track != t || id == null || lengthSent) {
                return;
            }
            if (bytes == null) {
                log.accept(name + ": length not measured: fetch failed");
                return;
            }
            long ms = Mp3Length.of(bytes);
            if (ms <= 0) {
                log.accept(name + ": length not measured: not an MP3");
                return;
            }
            lengthSent = true;
            emit("duration\t" + name + "\t" + id + "\t" + ms);
        }

        private void playNext() {
            // The urls of one play id are one track for the boost.
            int boost = track == null ? Integer.MIN_VALUE : track.boost;
            release();
            if (next == urls.length) {
                finish(true);
                return;
            }
            Track t = new Track();
            t.boost = boost;
            t.url = urls[next++];
            try {
                t.playback = (viaPcm ? pcm : backend).prepare(t.url, gain, t);
            } catch (IOException | RuntimeException e) {
                log.accept(name + ": " + e);
                fail();
                return;
            }
            track = t;
            setState(paused ? "paused" : "loading");
        }

        private void fail() {
            setState("error");
            finish(false);
        }

        private void finish(boolean ok) {
            release();
            emit("done\t" + id + "\t" + (ok ? 1 : 0));
            id = null;
            urls = null;
            setState("idle");
        }

        private void setState(String s) {
            if (!s.equals(state)) {
                state = s;
                emit("state\t" + name + "\t" + s);
            }
        }

        private final class Track implements Listener {
            Playback playback;
            String url;
            boolean isPrepared;
            /** This track's gain boost in millibels; MIN_VALUE when it got none. */
            int boost = Integer.MIN_VALUE;
            private boolean boostLogged;

            @Override
            public void prepared() {
                if (track != this) {
                    return;
                }
                isPrepared = true;
                if (boost != Integer.MIN_VALUE) {
                    applyBoost();
                }
                reportDuration();
                if (!paused) {
                    playback.start();
                    setState("playing");
                }
            }

            /** The channel gain with this track's boost as the player's volume. */
            private float boosted(float g) {
                return boost == Integer.MIN_VALUE
                        ? g
                        : g * Math.min(1f, (float) Math.pow(10, boost / 2000.0));
            }

            /** The boost lives in the track: minus as the player's volume; the plus is the backend's. */
            private void applyBoost() {
                playback.setGain(boosted(gain));
                try {
                    playback.setBoost(boost);
                } catch (RuntimeException e) {
                    if (!boostLogged) {
                        boostLogged = true;
                        log.accept(name + ": boost: " + e);
                    }
                }
            }

            @Override
            public void completed() {
                if (track == this) {
                    playNext();
                }
            }

            @Override
            public void error(String reason) {
                if (track == this) {
                    log.accept(name + ": " + reason);
                    fail();
                }
            }
        }
    }

    /** Runs a delayed task later on the core's thread and can take it back. */
    interface Scheduler {
        void postDelayed(Runnable task, long ms);

        void remove(Runnable task);
    }

    /**
     * This firmware's player reports completion as soon as the decoder reaches the end of the data,
     * before a track shorter than the output buffer has rendered: the frames are still queued, and
     * a release at once drops them. Such a completion is held until the track's length has had its
     * time to play.
     */
    static final class CompletionHold {
        /** A track that fits the output buffer is still silent when its completion comes early. */
        static final long MIN_LENGTH_MS = 500;
        /** The output starts up to ~180 ms after the player does; this leaves a margin past that. */
        static final long TAIL_MS = 300;
        /** Timing noise below this is not an early completion. */
        private static final long SLACK_MS = 50;

        private final LongSupplier clock;
        private final Scheduler scheduler;
        private long playedMs;
        private long segmentStart;
        private boolean open;
        private boolean released;
        private Runnable fire;

        CompletionHold(LongSupplier clock, Scheduler scheduler) {
            this.clock = clock;
            this.scheduler = scheduler;
        }

        void started() {
            segmentStart = clock.getAsLong();
            open = true;
        }

        void stopped() {
            if (open) {
                open = false;
                playedMs += clock.getAsLong() - segmentStart;
            }
        }

        /** The player's completion, handed to the listener now or once the rest has played. */
        void completed(PlayerCore.Listener listener, int durationMs) {
            stopped();
            if (durationMs <= 0) {
                // Without a length (HA's streamed answer) the track counts as the shortest that
                // completes early.
                durationMs = (int) MIN_LENGTH_MS;
            }
            long remain = durationMs + TAIL_MS - playedMs;
            // A completion this early cannot be the end of the sound.
            if (durationMs <= SLACK_MS || remain <= TAIL_MS + SLACK_MS) {
                listener.completed();
                return;
            }
            fire = () -> {
                if (!released) {
                    listener.completed();
                }
            };
            scheduler.postDelayed(fire, remain);
        }

        /** A pause during the hold: the track is over, so its completion goes out now. */
        void interrupted(PlayerCore.Listener listener) {
            if (fire != null) {
                release();
                listener.completed();
            }
        }

        void release() {
            released = true;
            if (fire != null) {
                scheduler.remove(fire);
            }
        }
    }
}
