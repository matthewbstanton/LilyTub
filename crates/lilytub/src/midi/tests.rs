//! Tests of the encodings.  Whole files are compared with LilyPond's in
//! `tests/midi.rs`.

use std::cmp::Ordering;

use crate::moment::Moment;
use crate::pitch::Pitch;
use crate::rational::Rational;
use crate::{boot, warn};

use super::audio::*;
use super::chunk::{Chunk, MidiHeader, MidiTrack};
use super::item::*;
use super::walker::PQueue;
use super::{be_u16, be_u24, be_u32};

fn r(n: i64, d: i64) -> Rational {
    Rational::new(n, d)
}

fn mom(n: i64, d: i64) -> Moment {
    Moment::from_main(r(n, d))
}

fn bytes(item: MidiItem) -> Vec<u8> {
    item.to_bytes().expect("bytes")
}

fn midi(item: impl Into<AudioItemRef>) -> MidiItem {
    MidiItem::get_midi(item.into()).expect("MIDI item")
}

/// A note in channel `channel` at moment zero.
fn note(pitch: Pitch, channel: i32, extra_velocity: i32) -> &'static AudioNote {
    let note = AudioNote::new(pitch, mom(1, 4), false, Pitch::default(), extra_velocity);
    note.item.channel.set(channel);
    AudioColumn::new(mom(0, 1)).add_audio_item(note);
    note
}

#[test]
fn variable_length_numbers() {
    assert_eq!(int2midi_varint_string(0), [0x00]);
    assert_eq!(int2midi_varint_string(0x7f), [0x7f]);
    assert_eq!(int2midi_varint_string(0x80), [0x81, 0x00]);
    assert_eq!(int2midi_varint_string(384), [0x83, 0x00]);
    assert_eq!(int2midi_varint_string(0x2000), [0xc0, 0x00]);
    assert_eq!(int2midi_varint_string(0x3fff), [0xff, 0x7f]);
    assert_eq!(int2midi_varint_string(0x4000), [0x81, 0x80, 0x00]);
    assert_eq!(int2midi_varint_string(0x1f_ffff), [0xff, 0xff, 0x7f]);
    assert_eq!(int2midi_varint_string(0x20_0000), [0x81, 0x80, 0x80, 0x00]);
    assert_eq!(int2midi_varint_string(0x0fff_ffff), [0xff, 0xff, 0xff, 0x7f]);
    // Only the low seven bits of a negative number survive.
    assert_eq!(int2midi_varint_string(-1), [0x7f]);
}

#[test]
fn big_endian_numbers() {
    assert_eq!(be_u16(0x0180), [0x01, 0x80]);
    assert_eq!(be_u24(0x0f_4240), [0x0f, 0x42, 0x40]);
    assert_eq!(be_u24(0x1234_5678), [0x34, 0x56, 0x78]);
    assert_eq!(be_u32(0x0102_0304), [0x01, 0x02, 0x03, 0x04]);
}

#[test]
fn moments_in_ticks() {
    assert_eq!(moment_to_ticks(mom(1, 4)), 384);
    assert_eq!(moment_to_ticks(mom(1, 12)), 128);
    // A grace note takes 9/40 of its notated length, rounded toward zero.
    assert_eq!(moment_to_ticks(Moment::new(r(0, 1), r(-1, 16))), -21);
    assert_eq!(moment_to_ticks(Moment::new(r(1, 4), r(-1, 8))), 340);
    assert_eq!(moment_to_real(Moment::new(r(1, 1), r(-1, 4))), 1.0 - 9.0 / 160.0);
}

#[test]
fn header_chunk() {
    let header = MidiHeader::new(1, 2, 384);
    assert_eq!(header.to_bytes().unwrap(), b"MThd\x00\x00\x00\x06\x00\x01\x00\x02\x01\x80");
}

#[test]
fn track_chunk() {
    let mut track = MidiTrack::new(3, false);
    assert_eq!(track.to_bytes().unwrap(), b"MTrk\x00\x00\x00\x00");
    track.push_back(384, MidiItem::EndOfTrack(MidiEndOfTrack));
    assert_eq!(track.to_bytes().unwrap(), b"MTrk\x00\x00\x00\x05\x83\x00\xff\x2f\x00");

    // With ports, the track starts by selecting the port of its number.
    let mut track = MidiTrack::new(3, true);
    track.push_back(0, MidiItem::EndOfTrack(MidiEndOfTrack));
    assert_eq!(track.to_bytes().unwrap(), b"MTrk\x00\x00\x00\x09\x00\xff\x21\x01\x03\x00\xff\x2f\x00");
}

#[test]
fn track_starts_notes_last() {
    lilytub_scheme::run(|| {
        let on = |semitone: i32| midi(note(Pitch::new(0, 0, r(semitone as i64, 2)), 0, 0));
        let off = |semitone: i32| {
            let MidiItem::Note(n) = on(semitone) else { panic!("not a note") };
            MidiItem::NoteOff(MidiNoteOff::new(&n))
        };
        let key = || midi(AudioKey::new(0, true));
        let summary = |track: &MidiTrack| track.events.iter().map(|e| (e.delta_ticks, e.midi.name(), bytes(e.midi)[1])).collect::<Vec<_>>();

        let mut track = MidiTrack::new(0, false);
        track.add(0, on(0));
        // At the same time as the note: goes before it.
        track.add(0, key());
        assert_eq!(summary(&track), [(0, "Midi_key", 0x59), (0, "Midi_note", 60)]);

        // Later: stays behind.
        track.add(10, on(2));
        track.add(0, on(4));
        // The end of a note jumps the notes that start at the same time and
        // takes over the delta time of the first of them.
        track.add(0, off(0));
        assert_eq!(
            summary(&track),
            [(0, "Midi_key", 0x59), (0, "Midi_note", 60), (10, "Midi_note_off", 60), (0, "Midi_note", 62), (0, "Midi_note", 64)]
        );
        // Not at the same time as the last event: appended.
        track.add(5, key());
        track.add(0, off(2));
        assert_eq!(summary(&track)[5..], [(5, "Midi_key", 0x59), (0, "Midi_note_off", 62)]);
    });
}

#[test]
fn meta_events() {
    assert_eq!(bytes(MidiItem::EndOfTrack(MidiEndOfTrack)), [0xff, 0x2f, 0x00]);

    assert_eq!(bytes(midi(AudioKey::new(2, true))), [0xff, 0x59, 0x02, 0x02, 0x00]);
    assert_eq!(bytes(midi(AudioKey::new(-2, false))), [0xff, 0x59, 0x02, 0xfe, 0x01]);

    assert_eq!(bytes(midi(AudioTempo::new(r(60, 4)))), [0xff, 0x51, 0x03, 0x0f, 0x42, 0x40]);
    // Microseconds per quarter note are rounded toward zero.
    assert_eq!(bytes(midi(AudioTempo::new(r(90, 4)))), [0xff, 0x51, 0x03, 0x0a, 0x2c, 0x2a]);

    let text = midi(AudioText::new(AudioTextType::TrackName, "upper:"));
    assert_eq!(bytes(text), b"\xff\x03\x06upper:");
    let text = midi(AudioText::new(AudioTextType::Lyric, "é"));
    assert_eq!(bytes(text), b"\xff\x05\x02\xc3\xa9");
    // The length is a variable-length number.
    let long = "x".repeat(200);
    let text = bytes(midi(AudioText::new(AudioTextType::Text, &long)));
    assert_eq!(text[..4], [0xff, 0x01, 0x81, 0x48]);
    assert_eq!(text.len(), 204);

    assert_eq!(bytes(MidiItem::Duration(MidiDuration::new(1.5))), b"<duration: 1.500000>");
}

#[test]
fn tempo_out_of_range() {
    lilytub_scheme::run(|| {
        // More than 0xffffff microseconds per quarter note.
        warn::expect_warning("Unsupported MIDI tempo (wholes/minute): 1/1000");
        assert_eq!(bytes(midi(AudioTempo::new(r(1, 1000)))), [0xff, 0x51, 0x03, 0xff, 0xff, 0xff]);
        warn::expect_warning("Unsupported MIDI tempo (wholes/minute): 100000000");
        assert_eq!(bytes(midi(AudioTempo::new(r(100_000_000, 1)))), [0xff, 0x51, 0x03, 0x00, 0x00, 0x01]);
    });
}

#[test]
fn time_signatures() {
    lilytub_scheme::run(|| {
        let sig = |num: Rational, den: Rational, clocks: i32| bytes(midi(AudioTimeSignature::new(num, den, clocks)));
        assert_eq!(sig(r(4, 1), r(4, 1), 24), [0xff, 0x58, 0x04, 0x04, 0x02, 0x18, 0x08]);
        assert_eq!(sig(r(6, 1), r(8, 1), 36), [0xff, 0x58, 0x04, 0x06, 0x03, 0x24, 0x08]);
        assert_eq!(sig(r(2, 1), r(1, 1), 96), [0xff, 0x58, 0x04, 0x02, 0x00, 0x60, 0x08]);
        // 4/(1/2) becomes 8/1 and 2/(8/3) becomes 6/8.
        assert_eq!(sig(r(4, 1), r(1, 2), 24)[3..5], [0x08, 0x00]);
        assert_eq!(sig(r(2, 1), r(8, 3), 24)[3..5], [0x06, 0x03]);
        // 9/12 has the measure length of 3/4, and 5/2 over 4 that of 5/8.
        assert_eq!(sig(r(9, 1), r(12, 1), 24)[3..5], [0x03, 0x02]);
        assert_eq!(sig(r(5, 2), r(4, 1), 24)[3..5], [0x05, 0x03]);

        // No power of two in sight: the measure length changes.
        warn::expect_warning("Unsupported MIDI time signature: (5)/(3)");
        assert_eq!(sig(r(5, 1), r(3, 1), 24)[3..5], [0x05, 0x01]);
        // Nothing to encode at all.
        warn::expect_warning("Unsupported MIDI time signature: (-1)/(4)");
        assert_eq!(sig(r(-1, 1), r(4, 1), 24), [0u8; 0]);
        warn::expect_warning("Unsupported MIDI time signature: (4)/(0)");
        assert_eq!(sig(r(4, 1), r(0, 1), 24), [0u8; 0]);
        // 300/4 has the measure length of 75/1, but 1200/4 that of 300/1.
        assert_eq!(sig(r(300, 1), r(4, 1), 24)[3..5], [75, 0x00]);
        warn::expect_warning("Unsupported MIDI time signature: (1200)/(4)");
        assert_eq!(sig(r(1200, 1), r(4, 1), 24), [0u8; 0]);
    });
}

#[test]
fn channel_events() {
    let cc = AudioControlChange::new(10, 0x40);
    cc.item.channel.set(3);
    assert_eq!(bytes(midi(cc)), [0xb3, 0x0a, 0x40]);

    for (type_, dir, expected) in [
        (PedalType::Sustain, START, [0xb1, 0x40, 0x7f]),
        (PedalType::Sustain, STOP, [0xb1, 0x40, 0x00]),
        (PedalType::Sostenuto, START, [0xb1, 0x42, 0x7f]),
        (PedalType::UnaCorda, STOP, [0xb1, 0x43, 0x00]),
    ] {
        let pedal = AudioPianoPedal::new(type_, dir);
        pedal.item.channel.set(1);
        assert_eq!(bytes(midi(pedal)), expected);
    }
}

#[test]
fn notes() {
    lilytub_scheme::run(|| {
        let on_and_off = |audio: &'static AudioNote| {
            let MidiItem::Note(on) = midi(audio) else { panic!("not a note") };
            (bytes(MidiItem::Note(on)), bytes(MidiItem::NoteOff(MidiNoteOff::new(&on))))
        };

        // Without a dynamic, the velocity is 90.  A note ends with a
        // note-on event of velocity zero.
        let (on, off) = on_and_off(note(Pitch::new(0, 0, r(0, 1)), 0, 0));
        assert_eq!(on, [0x90, 60, 90]);
        assert_eq!(off, [0x90, 60, 0]);

        let (on, off) = on_and_off(note(Pitch::new(-1, 6, r(-1, 2)), 2, 20));
        assert_eq!(on, [0x92, 58, 110]);
        assert_eq!(off, [0x92, 58, 0]);

        // A quarter tone up: the pitch wheel moves before the note starts
        // (with the delta time of the note-on event in between) and back
        // after it ended.  Halfway between two semitones, the even one wins.
        let (on, off) = on_and_off(note(Pitch::new(0, 0, r(1, 4)), 0, 0));
        assert_eq!(on, [0xe0, 0x00, 0x50, 0x00, 0x90, 60, 90]);
        assert_eq!(off, [0x90, 60, 0, 0x00, 0xe0, 0x00, 0x40]);
        let (on, _) = on_and_off(note(Pitch::new(0, 2, r(-1, 4)), 1, 0));
        assert_eq!(on, [0xe1, 0x00, 0x30, 0x00, 0x91, 64, 90]);

        // The transposition of the instrument is added.
        let transposed = AudioNote::new(Pitch::new(0, 0, r(0, 1)), mom(1, 4), false, Pitch::new(-1, 6, r(-1, 2)), 0);
        AudioColumn::new(mom(0, 1)).add_audio_item(transposed);
        assert_eq!(on_and_off(transposed).0, [0x90, 58, 90]);
    });
}

#[test]
fn velocities() {
    lilytub_scheme::run(|| {
        let velocity = |extra_velocity: i32, volume: Option<f64>| {
            let audio = note(Pitch::default(), 0, extra_velocity);
            if let Some(volume) = volume {
                let dynamic = AudioSpanDynamic::new(mom(0, 1), volume);
                dynamic.set_end_moment(mom(1, 1));
                audio.dynamic.set(Some(dynamic));
            }
            MidiNote::new(audio).velocity
        };
        assert_eq!(velocity(0, None), 90);
        assert_eq!(velocity(20, None), 110);
        assert_eq!(velocity(37, None), 127);
        assert_eq!(velocity(-90, None), 0);
        assert_eq!(velocity(-89, None), 1);
        // Out of range in either direction: full velocity, as in the
        // reference build of LilyPond.
        assert_eq!(velocity(38, None), 127);
        assert_eq!(velocity(1000, None), 127);
        assert_eq!(velocity(-91, None), 127);
        assert_eq!(velocity(-1000, None), 127);

        // The volume of the dynamic scales to 0-127, rounded toward zero.
        assert_eq!(velocity(0, Some(0.64)), 81);
        assert_eq!(velocity(0, Some(1.0)), 127);
        assert_eq!(velocity(0, Some(AudioSpanDynamic::DEFAULT_VOLUME)), 90);
        assert_eq!(velocity(0, Some(0.7 * AudioSpanDynamic::DEFAULT_VOLUME)), 62);
        assert_eq!(velocity(10, Some(0.5)), 73);
    });
}

#[test]
fn instruments() {
    lilytub_scheme::run(|| {
        let data_dir = boot::data_dir().expect("data directory");
        if boot::init(&data_dir).is_err() {
            panic!("{}", lilytub_scheme::report_error());
        }

        // The name is looked up in lower case, which the audio item keeps.
        let violin = AudioInstrument::new("Violin");
        violin.item.channel.set(2);
        assert_eq!(bytes(midi(violin)), [0xc2, 40]);
        assert_eq!(*violin.str.borrow(), "violin");

        warn::expect_warning("no such MIDI instrument: `kazoo'");
        assert_eq!(bytes(midi(AudioInstrument::new("kazoo"))), [0xc0, 0]);

        // The percussion flag is not part of the program number.
        assert_eq!(bytes(midi(AudioInstrument::new("drums"))), [0xc0, 0]);

        // No instrument, no event.
        assert!(MidiItem::get_midi(AudioInstrument::new("").into()).is_none());
    });
}

#[test]
fn dynamic_spans() {
    lilytub_scheme::run(|| {
        let span = AudioSpanDynamic::new(mom(1, 1), 0.5);
        assert_eq!((span.get_start_moment(), span.get_start_volume(), span.get_duration()), (mom(1, 1), 0.5, 0.0));
        span.set_end_moment(mom(2, 1));
        span.set_volume(0.5, 0.75);
        assert_eq!(span.get_duration(), 1.0);
        assert_eq!(span.get_volume(mom(1, 1)), 0.5);
        assert_eq!(span.get_volume(mom(3, 2)), 0.625);
        // The end is not part of the span, nor is anything before the start.
        warn::expect_warning("asked to compute volume at +1.000000 for dynamic span of duration 1.000000 starting at 1");
        assert_eq!(span.get_volume(mom(2, 1)), 0.75);
        warn::expect_warning("asked to compute volume at -0.500000 for dynamic span of duration 1.000000 starting at 1");
        assert_eq!(span.get_volume(mom(1, 2)), 0.5);

        warn::expect_warning("end moment (1/2) < start moment (1)");
        span.set_end_moment(mom(1, 2));
        assert_eq!(span.get_duration(), 0.0);

        warn::expect_warning("invalid start volume: -1.000000");
        warn::expect_warning("invalid target volume: nan");
        span.set_volume(-1.0, f64::NAN);
        assert_eq!(span.get_start_volume(), AudioSpanDynamic::DEFAULT_VOLUME);
        assert_eq!(span.get_volume(mom(1, 1)), AudioSpanDynamic::DEFAULT_VOLUME);
    });
}

#[test]
fn ties() {
    lilytub_scheme::run(|| {
        let new_note = |length: Moment, tie_event: bool| AudioNote::new(Pitch::default(), length, tie_event, Pitch::default(), 0);
        let first = new_note(mom(1, 4), true);
        let second = new_note(mom(1, 8), true);
        let third = new_note(mom(1, 2), false);
        second.tie_to(first, Moment::ZERO);
        // With tieWaitForNote, there may be a gap before the note.
        third.tie_to(second, mom(1, 16));
        assert!(std::ptr::eq(third.tie_head(), first));
        assert_eq!(first.length_mom.get(), mom(15, 16));
        assert!(second.length_mom.get().is_zero() && third.length_mom.get().is_zero());
        assert_eq!(
            third.to_string(),
            "#<Audio_note pitch c' len 0 tied to #<Audio_note pitch c' len 0 tied to #<Audio_note pitch c' len 15/16 tie_event> tie_event>>"
        );
    });
}

#[test]
fn columns_and_elements() {
    lilytub_scheme::run(|| {
        let column = AudioColumn::new(Moment::new(r(1, 4), r(-1, 8)));
        assert_eq!(column.ticks(), 340);
        let key = AudioKey::new(0, true);
        assert!(key.item.get_column().is_none());
        column.add_audio_item(key);
        assert!(std::ptr::eq(key.item.get_column().unwrap(), column));
        assert_eq!(column.audio_items.borrow().len(), 1);
        column.offset_when(mom(-1, 4));
        assert_eq!(column.when(), Moment::new(r(0, 1), r(-1, 8)));

        let elements: [AudioElementRef; 5] = [
            key.into(),
            AudioSpanDynamic::new(mom(0, 1), 0.5).into(),
            column.into(),
            AudioStaff::new().into(),
            AudioStaff::new_control_track().into(),
        ];
        assert_eq!(
            elements.map(AudioElementRef::name),
            ["Audio_key", "Audio_span_dynamic", "Audio_column", "Audio_staff", "Audio_control_track_staff"]
        );
        assert!(elements[0].as_item().is_some() && elements[1].as_item().is_none());
        assert!(elements[3].as_staff().is_some_and(|staff| !staff.is_control_track()));
        assert!(elements[4].as_staff().is_some_and(AudioStaff::is_control_track));
        assert!(elements[0].element().cause().is_none() && elements[0].element().origin().is_none());
    });
}

#[test]
fn priority_queue() {
    fn by_key(a: &(i32, char), b: &(i32, char)) -> Ordering {
        a.0.cmp(&b.0)
    }
    let drain = |queue: &mut PQueue<(i32, char)>| {
        let mut order = String::new();
        while queue.size() != 0 {
            order.push(queue.get().1);
        }
        order
    };

    let mut queue = PQueue::new(by_key);
    for (key, id) in [(5, 'e'), (3, 'c'), (4, 'd'), (1, 'a'), (2, 'b')] {
        queue.insert((key, id));
    }
    assert_eq!(queue.front().1, 'a');
    queue.delmin();
    assert_eq!(drain(&mut queue), "bcde");

    // Equal keys come out in the order of libc++'s heap algorithms.  It is
    // the order of the note-off events of a chord in LilyPond's MIDI files.
    for count in [2, 3, 5, 9] {
        for id in ('a'..='z').take(count) {
            queue.insert((0, id));
        }
        let expected = match count {
            2 => "ab",
            3 => "abc",
            5 => "abdec",
            _ => "abdhigfec",
        };
        assert_eq!(drain(&mut queue), expected);
    }
}
