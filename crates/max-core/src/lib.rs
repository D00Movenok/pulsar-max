//! No pulsar crates here: `pulsar-lan` uses netlink and does not build outside Linux, while this
//! logic has to be tested on the host.
#![forbid(unsafe_code)]

pub mod ambient;
pub mod audio;
pub mod backoff;
pub mod clock;
pub mod clockfont;
pub mod commands;
pub mod dialog;
mod gif;
pub mod gifanim;
pub mod identity;
pub mod inflight;
pub mod input;
pub mod led_fx;
pub mod ledpattern;
pub mod leds;
pub mod lux;
pub mod media;
pub mod mic;
pub mod music_out;
pub mod music_spectrum;
pub mod package;
pub mod pcm;
pub mod pixelfont;
pub mod player_proto;
pub mod preroll;
pub mod ring;
pub mod roll;
pub mod screen;
pub mod settings;
pub mod spectrogram;
pub mod spectrum_sync;
pub mod speech_numbers;
pub mod thinking;
pub mod timers;
pub mod wifi;
