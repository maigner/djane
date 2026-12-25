# djane — plan

A two-deck DJ application in Rust for live performance: MP3 playback from a local
library, a master output and a headphone cue output on a MOTU M4, crossfade and scratch
from a Korg KP3 or the touchpad, a 3-band EQ per deck, beat and key analysis with
cached results, tempo matching with optional key-lock, and a MIDI clock for an
external sampler.

Target: this MacBook (Intel i7-8850H, x86_64, macOS 15) first; Linux as a second
target from the same code.

Status: milestones 0 and 1 are done and confirmed at the hardware, except for the
KP3 checks (waiting for the KP3) and the 30-minute run. Milestone 2 is done and
confirmed by hand. Milestone 3 is done and confirmed by hand, except for the key
check, which is put off. Milestones 4 and 5 are done and confirmed by hand.
Milestone 6 is done: scratching is confirmed by hand, a few nudge checks are
still open. Milestone 7 (MIDI in) is built and tested against a pretend
controller; its checks with the KP3 are open. Milestone 8 (MIDI clock) is built
and tested against a pretend sampler; its checks with the sampler and a MIDI
cable are open. Milestone 9 (live-ready) is built: settings, device-loss
recovery, keys, the app bundle, and a Linux build that passes its tests; its
checks at the hardware, and on a Linux machine with sound, are open. That is
every milestone built. On 24 December the whole app was gone through for
faults; what was found is fixed (section 11, "The audit of 24 December"),
and what that leaves to be checked by hand is listed there. The checklists
are in section 11. Items marked **VERIFY** are assumptions about hardware
that those checks settle before anything is built on them.

---

## 1. What the app does

| Requirement | How it is met |
|---|---|
| Two simultaneous tracks | Both decks mixed in the app; master mix → M4 out 1/2 → main speakers |
| Play MP3 from disk | Whole track decoded to RAM on load (needed for scratch and reverse) |
| Crossfade + scratch via KP3 | MIDI input with a KP3 preset and MIDI-learn |
| Crossfade + scratch without the pad | Mouse/touchpad on the crossfader and on the waveform |
| Simple library search | One root folder, in-memory index, type-to-search |
| Separate playlist per deck | Playlist A and Playlist B, persisted as `.m3u8` |
| Pre-listen on headphones | Cue bus → M4 out 3/4 → mixer → headphones on the mixer; per-deck CUE and a cue/master blend (section 6) |
| Beat detection | Offline analysis when a track is added to a playlist |
| MIDI clock to a sampler | Clock derived from the master deck's beat grid and current speed |
| Tempo match | BPM shown in playlists, pitch control, SYNC to the other deck |
| Key-lock | Per-deck KEY switch, on by default; time-stretcher in the deck (section 4) |
| 3-band EQ per deck | Low / mid / high with full kill, in the app, ahead of the cue tap (section 4) |
| Key detection | Analysed with the tempo; shown in playlists; compatible tracks marked (sections 7, 8) |
| Tempo and key cache next to the MP3 | Hidden sidecar file `.<track>.mp3.djane.json` |
| Tell the app where the ONE is | "Set ONE" at the playhead, stored in the sidecar |

Out of scope for the first version: effects, recording, streaming services,
formats other than MP3 (the decoder supports more; enabling them later is cheap).

---

## 2. Hardware setup

```
                    USB-C
   MacBook ◄──────────────────► MOTU M4
                                 │  out 1/2 ──────────► main speakers  (master mix; big knob = volume)
                                 │  out 3/4 ──────────► mixer channel ──► headphones  (cue)
                                 │  phones  ── not used  (it carries out 1/2, the master)
                                 │
   KP3  MIDI OUT ───────────────►│ MIDI IN
   sampler MIDI IN ◄─────────────│ MIDI OUT   (clock)
```

- The M4 has four line outputs and one MIDI in / one MIDI out on 5-pin sockets, so
  it covers audio and both MIDI connections. A separate USB MIDI interface is
  not required.
- The master mix is on outputs 1/2 so that the M4's big monitor knob, which acts
  on those outputs, is the main volume control.
- The cue feed is on outputs 3/4 and goes into a mixer channel; the headphones
  plug into the mixer. That channel must feed the mixer's headphones without
  reaching its main output (PFL/cue button, or the channel fader kept down).
- Outputs 3/4 have no knob and leave the M4 at full level, so headphone volume is
  set on the mixer. Start with that mixer channel turned down.
- The M4's own headphone socket plays outputs 1/2 only and cannot be switched to
  3/4. It would carry the master mix, so it is not used for pre-listening.
- If the KP3 should also follow the clock (for its tempo-synced effects), chain it
  from the sampler's MIDI THRU, or connect the KP3 by USB as a second MIDI port.
  **VERIFY:** that the KP3's USB MIDI works on macOS 15 with Apple's built-in
  driver. Korg's own KP3 driver stops at macOS 10.14 and Korg says to use Apple's
  driver from 10.15 on, but does not name the KP3 specifically.
- Set the M4 to 44.1 kHz. Most MP3s are 44.1 kHz, and matching rates lets the
  app play them without resampling.
- On Linux the M4 is a class-compliant 4-channel device; no driver needed.

---

## 3. Architecture

```
            ┌──────────────────────── UI thread (egui) ───────────────────────┐
            │ decks · waveforms · crossfader · library search · playlists     │
            └───────┬──────────────────────────────▲─────────────────┬────────┘
           commands │ (lock-free queue)            │ state           │ jobs
                    ▼                              │ (atomics)       ▼
 MIDI in ──► ┌──────────────── audio callback (real time) ───┐   ┌── worker pool ──┐
 (KP3)       │ Deck A ─┐                                     │   │ decode MP3      │
             │         ├─ crossfader ─ routing ─► 4 ch out   │   │ analyse beats   │
             │ Deck B ─┘                                     │   │ build waveform  │
             └──────────────┬────────────────────────────────┘   │ read/write      │
                            │ beat position + tempo snapshot     │ sidecars        │
                            ▼                                    └─────────────────┘
                  MIDI clock thread ──► MIDI out (sampler)
```

Rules for the audio callback: no allocation, no locks, no file or MIDI I/O.
Commands arrive over two single-producer queues, one from the window and one
from the MIDI thread (so that a pad or crossfader on a controller does not wait
for the window); decoded tracks are handed over as ready-made buffers and
returned to a worker thread to be freed.

### Workspace layout

```
djane/
  Cargo.toml              workspace
  crates/
    djane-analysis/       decode, beat/tempo and key analysis, waveform peaks, sidecar I/O
    djane-engine/         decks, resampler, key-lock, scratch model, EQ, crossfader, routing
    djane-audio/          audio devices: find an output, run the engine on it
    djane-midi/           MIDI input, mapping + learn, the pad's modes; MIDI clock generator (milestone 8)
    djane-library/        folder scan, tag reading, search index, playlists, settings
    djane-files/          writing the app's small files whole or not at all
    djane/                the app: egui UI, config, wiring  (binary)
    djane-cli/            `devices`, `tone`, `play`, `mix`, `midi-monitor`, `analyze`,
                          `clock-test`; not built: `sidecars`  (binary)
```

The engine and analysis crates have no UI or device dependencies, so they are
tested headless by rendering audio into buffers. `djane-audio` was added during
milestone 1 so that the app and the command-line tool share one device layer.

### Libraries

| Purpose | Crate | Why |
|---|---|---|
| Audio output | `cpal` | CoreAudio on macOS, ALSA/JACK on Linux, multi-channel devices |
| MP3 decode | `symphonia` | Pure Rust, no system dependencies |
| Key-lock | `signalsmith-stretch` | Rust wrapper around the Signalsmith Stretch C++ library; both MIT; made for real-time use. Building it needs a C++ compiler and libclang |
| MIDI I/O | `midir` | CoreMIDI + ALSA from one API |
| UI | `egui` / `eframe` | Single binary, custom-painted waveforms, runs on macOS and Linux |
| Real-time queues | `rtrb` | Wait-free single-producer/single-consumer ring buffer |
| FFT | `realfft` | For the onset detector and the key detector |
| Tags | `lofty` | ID3 artist/title/album |
| Scan, parallelism | `rayon` | Tag reading in parallel, background analysis (the folder walk itself is a few lines of standard library) |
| Search | `unicode-normalization` | Accent-insensitive matching |
| File dialogs | `rfd` | Native open/save dialogs |
| Files | `serde`, `serde_json`, `toml`, `directories` | Sidecars, config, app data paths |

Everything is permissively licensed. The key-lock library is the only C++
dependency; it needs a C++ compiler and libclang at build time (both come with
the Xcode command-line tools on macOS). On Debian or Ubuntu the whole build
needs `pkg-config`, `libasound2-dev` (sound and MIDI), `libclang-dev` and a C++
compiler (`build-essential`) next to Rust; nothing else, as tried in milestone
9. File dialogs go through the desktop's portal service. Beat and key analysis are written in this project
rather than bound from aubio or QM-DSP, which are GPL; the algorithms in section 7
are a few hundred lines each. The EQ is a handful of standard filters and needs
no library.

---

## 4. Audio engine

Signal chain per deck, in the default routing:

```
track ─► direct path / key-lock ─► EQ ─┬─► level ─► crossfader ─► master bus ─► out 1/2
                                       └─► CUE switch ──────────► cue bus ────► out 3/4
```

**Deck.** Holds a decoded track (interleaved stereo `f32`, about 20 MB per minute)
and a playhead as a fractional frame position. A deck has two ways of producing
sound and switches between them with a short crossfade (about 10 ms):

- **Direct path.** Each output frame is read at `position`, and the position
  advances by `rate`. At `rate = 1.0` with matching sample rates, samples are
  copied unchanged; otherwise 4-point Hermite interpolation. Pitch moves with
  speed, like vinyl. No latency. This path handles scratch and reverse.
  "Copied unchanged" needs the playhead on a whole sample, so a jump (seek,
  sync, back from a scratch) lands on one when the deck plays at the track's
  own rate, and a deck left between two samples by a hand or a nudge is eased
  onto them within 23 ms. Between two samples every sample is worked out from
  its neighbours, at the cost of treble: 3.5 dB at 15 kHz half-way between.
- **Key-lock path.** The track is fed through a time-stretcher that changes tempo
  and leaves pitch alone.

**Which path is used**

| Situation | Path |
|---|---|
| KEY off | Direct |
| KEY on, pitch control at zero | Direct (bit-exact; nothing to correct) |
| KEY on, pitch control moved | Key-lock |
| Deck held for scratching, or spinning up/down | Direct, whatever KEY says |

Scratching through a time-stretcher sounds wrong and responds late, so a held
deck always drops to the direct path and returns to key-lock once it is back at
steady speed.

**Key-lock details, as built**

- KEY is a switch on each deck. Decks start with it on; the settings window
  ("Settings…" in the top bar), or `key_lock = false` in `settings.toml`,
  changes that.
- The stretcher delays what passes through it by about 120 ms. Because the
  whole track is in memory, the deck feeds it from that far *ahead* of the
  playhead, so what comes out belongs to the playhead's position. What is
  heard, the waveform, SYNC and the MIDI clock stay aligned: measured, a click
  comes out within 0.3 ms of where the playhead says it is, with no drift over
  five minutes.
- After a jump (seek, load, a sync jump) the stretcher starts afresh on the
  audio just before the playhead, so that it is at full level from the first
  sample. That costs a burst of work once per jump; two decks never do it in
  the same buffer.
- Sync works on the playhead, which moves the same way with or without
  key-lock, so synced decks stay in step either way.
- Two settings of the library can be chosen with `key_lock_quality` in
  `settings.toml`: `"high"` (the default, the library's standard setting) and
  `"light"` (shorter analysis blocks, work spread evenly; about half the peak
  load). Which sounds acceptable has to be judged by ear.
- Load on this Mac at 256 frames, both decks stretching, measured on a real
  output stream: the worst buffer took 50 % of the time available on "high" and
  26 % on "light"; without key-lock it is 3 %.
- Speeds outside half to double are played plainly, pitch moving with speed.
- The stretcher works on the track's own samples and corrects for a track whose
  sample rate differs from the device's in the same step.

**Scratch, as built.** A deck's record is moved by the motor, by a hand, or
is coasting back to the motor's speed after a hand has let go.

- A hand (the mouse now, the KP3's pad in milestone 7) reports where it wants
  the playhead, with the time of each report. The engine replays the path
  through those reports a short, fixed delay later (40 ms for the mouse), by
  which time both ends of each stretch are known, and glides along it. That is
  what keeps the pitch steady though reports come only sixty times a second and
  at uneven moments; the price is that the sound follows the hand by that delay.
  The waveform itself follows the hand at once.
- Under a hand the record sounds as a record does, forward or backward, pitch
  moving with speed, whether the deck is switched to play or not. Key-lock
  steps aside (with a short crossfade) and comes back once the record is up to
  speed again.
- When the hand lets go of a deck that was playing in step with the other one
  when it was grabbed (matched by SYNC, by Hold, or by hand: the same tempo and
  the beats together), the deck goes back, with a short fade, to where it would
  be had nobody touched it. It is then in step again, bar for bar.
- Any other playing deck picks up the motor's speed from where the hand left
  it, within about 80 ms; a stopped deck comes to rest there. That is how a
  track is moved to another place by hand.
- The hand cannot move the playhead past the ends of the track.

**Two fingers on the trackpad.** With the pointer over a deck's zoomed waveform,
a stroke of two fingers is a nudge or a scratch, depending on which way it
goes; that is settled by the first three points the fingers travel and holds
until they lift.

- **Sideways: nudge.** A playing deck is moved against where it would
  otherwise be, 2 ms per point scrolled: to the left is forward. It follows the
  fingers as they move and has arrived about a tenth of a second after they
  stop, by running faster or slower for a moment (at most 70 % faster, 35 %
  slower). The pitch control stays where it is, and with key-lock on the pitch
  does not move. On a stopped deck it moves the playhead directly.
- **Up and down: scratch.** The record is under the fingers as under the mouse:
  4 ms of track per point, up is forward. While the fingers rest it is held;
  when they lift it is let go, with the same rules for going back into step.
- The strokes are read from the window's raw scroll events. The window's own
  scroll value is smoothed over several frames, and macOS goes on sending
  "coasting" events after the fingers lift; both are left out, so that a deck
  stops when the fingers stop and a scratch ends when they lift.
- A mouse wheel has no strokes; its notches nudge.
- Directions assume natural scrolling, the macOS default.

**Scratch, nudge and sync hold.** A held deck that is scratched is left to the
hand, and is back in step when the hand has let go. A held deck that is
nudged stays where the nudge left it: hold then keeps the tempo matched and
that offset, so a pair whose grids are slightly out can be corrected by ear.
A held deck does not follow the other deck while that one is under a hand.

**Crossfader.** One value 0..1 with two curves: constant-power (blending) and sharp
cut (scratching). Applied as smoothed per-deck gain.

**EQ.** Each deck has a 3-band EQ: low, mid, high.

- Built as a crossover: the signal is split at 250 Hz and 2.5 kHz (both
  adjustable in settings) with 24 dB/octave Linkwitz-Riley filters, each band gets
  its own gain, and the bands are summed again. This design sums back to a flat
  response when the knobs are at centre.
- Each knob runs from full kill to +6 dB, with unity at centre. Double-click
  returns a knob to centre; each band also has a kill button.
- With all three knobs at centre the EQ is bypassed and the signal passes
  unchanged.
- Gain changes are smoothed, so fast moves and kills do not click.
- The EQ sits before the cue tap, so the headphones hear the EQ'd deck, as on a
  DJ mixer.
- CPU cost is a few filters per deck, which is negligible next to key-lock.

**Levels.** Both decks share one mixer channel, so their balance is set in the
app: each deck has a level control and a meter, and analysis supplies an automatic
gain offset so tracks start at similar loudness. The master bus has a meter with
a clip indicator and a headroom trim, because two decks summed at full level, or
an EQ band boosted, can exceed full scale.

**Routing.** The engine produces four buses — Deck A, Deck B, Master, Cue — and a
routing preset maps buses to output channel pairs (section 6).

**Device handling.** Device, sample rate and buffer size (default 256 frames) are
chosen in settings and remembered. If the device disappears mid-set, the engine
keeps its state and reopens when the device returns. With a 2-channel device
(laptop speakers), the Master bus is used so the app is usable without the M4.

---

## 5. Controls

### KP3 (MIDI)

As built in milestone 7.

**Ports.** The app listens to every MIDI input there is, on any channel, and
looks once a second for ports that have come or gone; there is nothing to
select. Everything to do with MIDI is in one window, opened with "MIDI…" in
the top bar, with a page for the controller and a page for the clock. (It was
a line in the mixer strip and two windows at first; moved out to leave the
strip to the crossfader.) The controller's page names the ports; a lamp next to
the "MIDI…" button, and on the page, lights when anything arrives. Messages
that are not controllers or notes (clock, active sensing) are ignored.

A port goes by its own name, on both systems. Linux gives "M4:M4 MIDI 1 36:0"
(the client, the port, their numbers); djane keeps "M4 MIDI 1", as the numbers
depend on what was plugged in first and a clock output chosen by them would not
be found again another day (`port.rs`). The ports the app listens with show up
among the outputs there; the clock does not offer them.

**Mapping.** The KP3's factory settings send pad X as CC 12, pad Y as CC 13 and
touch on/off as CC 92 (**VERIFY** with `midi-monitor`, milestone 0); these are
the mapping the app starts with. The controller's page of the MIDI window
lists everything that can be mapped: press Learn next to an entry, then move
the knob or press the button. A control does one thing and a thing has one
control; Clear unmaps, "KP3 preset" starts over. The mapping is kept in
`midi.toml` in the settings folder:

```toml
pad_width_beats = 1.0

[[map]]
control = "cc 12"      # or "note 36"
does = "pad.x"
```

What can be mapped: the pad (`pad.x`, `pad.y`, `pad.touch`), the pad's mode
(`pad.fade`, `pad.scratch_a`, `pad.scratch_b`, `pad.next`), `crossfader`,
`cue_mix`, `headroom`, and per deck (`deck_a.…`, `deck_b.…`) `play`, `cue`,
`sync`, `hold`, `key_lock`, `load_next`, `pitch`, `level`, `eq_low`, `eq_mid`,
`eq_high`, `kill_low`, `kill_mid`, `kill_high`.

- A button is a key (note-on), or a controller going from below 64 to 64 or
  above; holding it or letting go does nothing more.
- A knob sets its target to where the knob is, at once (no pick-up: the value
  jumps if the knob and the screen disagree). EQ and pitch knobs are exactly
  flat / zero at the knob's middle step (64). A pitch knob covers the range the
  deck's pitch control is set to.

**The pad's three modes**, chosen on the controller's page of the MIDI window
or, while playing, by mapped buttons (or keys in `keys.toml`):

- **Crossfade** — X is the crossfader, absolute: left is deck A.
- **Scratch A / Scratch B** — a finger on the pad is a hand on that deck's
  record, with the same engine path as the mouse (section 4). Where the finger
  comes down, the record stays; from there it follows the finger, right being
  forward. The full width of the pad is `pad_width_beats` beats of that deck's
  track (default one; 120 BPM is assumed for a track without a tempo), so one of
  the pad's 127 steps is about 4 ms of track. Lifting the finger lets go: a
  playing deck carries on, or goes back in step if it was (section 4).
  Y works the crossfader over half its travel: at the bottom the scratched deck
  is silent, at the top the crossfader is in the middle; the other deck is never
  cut. With the Cut curve that makes Y a switch near the bottom of the pad. To
  scratch without it, clear "Pad: up–down" in the mapping.

The sound follows the finger by 30 ms (`SCRATCH_DELAY_S`): the engine replays
the pad's reports that much later so that it always has the next one to move
toward. **VERIFY** with the KP3 how often it reports; the delay can come down
to a little over that gap.

**Timing.** The pad and the crossfader go from the MIDI thread straight to the
engine through a second command queue, without waiting for the window; the
window is told where the crossfader went. Buttons and knobs go through the
window, which is woken for them.

**Plugging.** A controller is found within a second of being plugged in. Pulled
out, it is dropped the same way; if a finger was on the pad, the record is let
go. Nothing else changes.

`cargo run -p djane-midi --example pretend_pad -- 12=100 wait=20 loop` is a
pretend controller (a virtual MIDI port that sends what its arguments say), for
trying all this without hardware.

### Mouse / touchpad

- Crossfader: drag the slider; keys for hard-left / centre / hard-right.
- Scratch: press and drag on the zoomed waveform — the audio under the cursor
  stays under the cursor. Release to resume.
- Two fingers on the trackpad over the zoomed waveform: sideways nudges the deck
  (2 ms per point, left is forward), up and down scratches it (4 ms per point,
  up is forward).
- Seek: click on the overview waveform.
- EQ and level: drag a knob up/down or scroll over it; double-click resets it.

### Keyboard

As built in milestone 2: `⌘F` (Ctrl+F on Linux) puts the cursor in the search
field; up and down move through the results; `Enter` adds the selected result to
playlist A and `Shift+Enter` to playlist B.

As built with the headings in the library (section 10): the arrows go from
heading to heading in the folded list, and from track to track where tracks are
listed, past the heading above them; `Page Up` and `Page Down` move by what is
in view; `Home` and `End` go to the ends of the list while the search field is
empty (with text in it they move in the text). On a heading whose tracks are
folded away, `Enter` lists them, and folds those that were listed.

As built in milestone 9:

- **Typing anywhere searches.** Text typed while the cursor is in no field goes
  to the search field, and the cursor with it.
- **Shortcuts**, all with Ctrl so that plain typing stays free for searching.
  Laid out for the left hand (deck A) and the right hand (deck B), on keys that
  sit in the same place on English and German keyboards and do not edit text
  in the search field on Linux:

  | | Deck A | Deck B |
  |---|---|---|
  | play / pause | Ctrl+Q | Ctrl+U |
  | CUE | Ctrl+W | Ctrl+I |
  | SYNC | Ctrl+E | Ctrl+O |
  | KEY | Ctrl+R | Ctrl+P |
  | set the ONE | Ctrl+T | Ctrl+J |
  | load next from playlist | Ctrl+G | Ctrl+L |

  Crossfader to deck A, the middle, deck B: Ctrl+B, Ctrl+N, Ctrl+M.
- They are kept in `keys.toml` in the settings folder, which the app writes if
  it is missing, with the instructions for changing it and the list of
  everything a key can do (the same things a button on a MIDI controller can be
  mapped to, through the same code). Changes apply at the next start. Mistakes
  in the file are named in the settings window; the lines that are right still
  work. The settings window lists the keys in force.
- A key held down acts once.
- With the cursor in a text field, a shortcut of one's own on a key that types
  (Space, a letter) is left to the field.
- ⌘Q and the window's close button ask first while a deck is playing. (The menu
  bar's own Quit would end the app at once; the standard menu is switched off
  for that, and ⌘Q and ⌘M are taken by the app.)

---

## 6. Output routing and pre-listen

Routing is one small table that maps the engine's buses to output pairs. Three
presets are built; "Master + cue" is the default.

**Preset 1 — "Master + cue" (default)**

- Master mix (A + B through levels and crossfader) → out 1/2 → main speakers.
  The M4's big monitor knob is the main volume.
- Cue bus → out 3/4 → a mixer channel → headphones plugged into the mixer.
  Headphone volume is set on the mixer.
- **CUE** on a deck sends that deck to the headphones after its EQ but before its
  level control and the crossfader, so it is heard there at full level while
  silent in the room.
- A cue/master blend knob mixes the room sound into the headphones for
  beat-matching by ear.
- **Audition**: a track in the library or a playlist can be played straight to the
  cue bus without loading it onto a deck.
- Confirmed on the hardware: the M4's big knob changes the level of out 1/2 and
  leaves out 3/4 alone.

**Preset 2 — "Two channels"**

- Deck A → out 1/2, Deck B → out 3/4, each on its own mixer channel; the app
  crossfader still applies, and CUE bypasses it for that deck.
- Pre-listen then happens on the mixer (PFL/cue button, headphones in the mixer).
  The M4's headphone socket is no use in this preset (it carries Deck A only).

**Preset 3 — "Stereo"** — Master → 1/2. For laptop speakers and development.

---

## 7. Analysis and the sidecar file

Analysis runs when a track is added to a playlist (and can be run for a whole
folder from `djane-cli`). It runs on a worker pool at low priority, capped at
cores − 2, so it cannot disturb playback during a set. The playlist row shows
"analysing…" until the BPM appears.

**Steps, as built**

1. Onset curve: about 172 times a second, how much new sound starts, from
   the rise in the spectrum between one short frame and the next. Bass onsets
   count three times over, so that the grid lands on the kicks and not on the
   off-beat hi-hats, which are often the sharpest onsets.
2. Tempo estimate: how the onset curve repeats, window by window, with a
   preference for tempi near 120 BPM to settle half/double ambiguity (60 to
   200 BPM are considered).
3. One steady grid: a single beat length and phase are fitted to all onsets
   of the track at once. This is what most dance music gets. It is precise
   enough for the grid to stay on the beat over the whole track, and
   breakdowns without drums cannot pull it off.
4. Steadiness check: window by window, does the rhythm sit on that grid? If
   three quarters of it does, the track is steady and has one segment.
5. Otherwise the beats are followed one by one and described as several
   steady segments, each fitted like the one grid above. This is the
   "tempo(s)" in the sidecar: tracks with a tempo change, a live drummer, or
   splices where the beat jumps.
6. First guess at the ONE: the beat of four on which, over the track, most
   new bass appears compared with the beat before. This is only a guess; the
   user's setting always wins.
7. Key: measure how much energy falls on each of the 12 pitch classes across
   the track (corrected for tracks not tuned to A = 440 Hz), then match that
   profile against the 12 major and 12 minor keys. The result is one key plus
   a confidence.
8. Loudness, for an automatic gain offset. It is measured and stored; nothing
   applies it yet.

Analysis takes a bit over a second per track on this Mac.

**How it did on real music.** On the first 40 tracks of the music folder (90s
dance and pop), 38 got one steady grid with a confidence of 75 % or more, at
tempi such as 140.00, 128.98, 127.99 and 100.00. The other two are honest
cases: one has splice points where the beat jumps, the other is swing at about
174 BPM read at half tempo. Tracks above roughly 170 BPM may come out at half
tempo; the ×2 button fixes that. Whether the grids sit right by ear, and how
often the ONE guess is right, has not been judged yet.

Key detection is less reliable than tempo detection. Compared from memory with
the known keys of some of those tracks, it was right for about half and a fifth
away (a neighbouring key on the wheel, which still mixes) for most of the rest.
Low confidence is shown, and the key can be corrected by hand.

**Sidecar** — `Song.mp3` → `.Song.mp3.djane.json`, in the same folder. The leading
dot hides it in Finder and in Linux file managers:

```json
{
  "version": 1,
  "source":   { "size": 9482113, "mtime_s": 1793643730, "duration_s": 372.41 },
  "analysis": { "rhythm": "djane-beat/1", "key": "djane-key/1",
                "confidence": 0.97, "one_confidence": 0.41 },
  "tempo": {
    "bpm": 126.00,
    "segments": [ { "start_s": 0.482, "bpm": 126.00, "beats": 781 } ]
  },
  "grid":     { "beats_per_bar": 4, "one_s": 0.482, "edited_by_user": true },
  "key":      { "name": "A minor", "camelot": "8A", "confidence": 0.81, "edited_by_user": false },
  "gain_db":  -2.1
}
```

- Times are seconds from the first decoded sample. The same decoder is used for
  analysis and playback, so positions line up exactly.
- `size` + `mtime_s` detect a changed file. What analysis produced is then
  measured again; what the user corrected is kept, because retagging a file
  changes its size without changing its music.
- `analysis` records which analyses have run, so that a track in which no beat
  was found is not analysed again on every start.
- `edited_by_user` protects manual corrections, separately for the grid and the
  key: re-analysis never overwrites them.
- The key is stored both as a name and as its Camelot code (the DJ wheel notation
  where neighbouring codes mix well). Flats and sharps are written with plain
  letters: "Eb minor", "F# minor".
- A sidecar that lacks a section gets only that section computed and added, so a
  later analysis feature does not force a full re-analysis of the library.
- If the music folder is read-only, sidecars go to the app's cache folder, under
  a name made from the track's path. Where a track has one in both places, the
  one written last counts (the one in the cache folder if both carry the same
  time), and the next one written beside the track removes the other.
- A sidecar written by a later version of djane (a higher `version`) is left as
  it is: this version cannot read it, so it measures the track afresh each time
  it is loaded and writes nothing. Sections this version does not know are
  written back untouched.
- Waveform peaks are computed when a track is loaded (it takes a fraction of a
  second) and are not stored.
- Because the sidecar is hidden, moving or renaming a single MP3 by hand leaves it
  behind: the track is analysed again and manual grid edits for it are lost.
  Moving a whole folder keeps them together. `djane-cli sidecars` (not built
  yet) will list and remove orphans.
- If the music folder is synced (Nextcloud, for example), the sidecars are
  synced with it.

**Correcting the grid** (per deck, results saved to the sidecar at once):

- **ONE** — the beat nearest the playhead becomes beat 1 of the bar.
- **◀ ▶** shift the grid by 5 ms (1 ms with Shift held); **½** moves it by half
  a beat, for a grid that sits on the off-beats; **×2** and **÷2** for
  half/double errors; **Tap** (four taps or more) sets a steady tempo by hand,
  with the last tap as the ONE; beats per bar are selectable (default 4).
- The zoomed waveform shows eight seconds around the playhead with the beat
  lines over it, each numbered within its bar, the ONE drawn heavier.

**Correcting the key**: pick another from the Key list on the deck; saved to the
sidecar at once and marked as edited.

---

## 8. Tempo and key matching

As built in milestone 4.

**What goes with what is playing**

- The reference is the deck that is playing; if both play, the one the
  crossfader favours. Its tempo and key are taken as they sound now, at its
  current pitch setting.
- In the playlists and the library, a track's tempo is shown in green when it
  can be brought to the reference tempo within ±8 %, as it is or at half or
  double time. Its key is shown in green when it is the same key, the relative
  major or minor, or one step either way on the wheel.
- Tempo and key are known for tracks that have been analysed: those that have
  been in a playlist or on a deck, or all of them after **Analyse all** in the
  library's More menu (about a second per track, in the background; it writes a
  hidden sidecar next to every track).
- Search filters: `bpm:120-128` (or `bpm:126` for within half a BPM) and
  `key:8A` (or several, `key:8A,9A,8B`). Tracks that have not been analysed
  do not pass a filter.
- The playlist File menu sorts by tempo or by key.

**Pitch**

- Each deck's pitch control has a row of its own and a range button that steps
  through ±8, ±16 and ±50 %. The deck's title shows original and current BPM.
- Without key-lock the pitch moves with the tempo, about 6 % per semitone; the
  title then shows the key the deck actually sounds in ("8A ▶ 9A").

**Sync**

- **SYNC** matches a deck to the other one, once. Its speed is set so that both
  play at the same tempo. If both are playing, it is also jumped, the short way
  and with a 4 ms fade, to where its beats fall together with the other deck's;
  bars too, if both tracks count the same beats to the bar. A stopped deck only
  gets the tempo.
- A track at about half or double the other's tempo is matched at that ratio
  rather than bent to the same number: sync never moves a track by more than
  about 40 % either way.
- **Hold** keeps a deck matched: its tempo follows the other deck (also through
  a tempo change in the other track or a move of its pitch control), small
  drifts are eased out, and it starts in step when Play is pressed. Moving the
  held deck's own pitch control ends the hold.
- Sync works on the audio thread, on the beat grids from the sidecars, so the
  match is exact to the sample: it is as good as the two grids are. A grid
  corrected with the grid tools is used from the next sync on.
- The pitch control shows the speed sync has set, and widens its range if it
  has to.

**Output delay.** The engine's positions run ahead of what is heard by the
output delay (about 12 ms here: the audio system's delay plus one buffer; the
status line shows it). The deck display, the ONE button and Tap allow for it,
and ONE and Tap act when the mouse button goes down rather than when it comes
back up.

---

## 9. MIDI clock

As built in milestone 8.

The clock does not listen to the audio. It is computed from the followed deck's
beat grid and its current speed, which is exact and has no detection lag.

- 24 ticks per beat, plus Start and Stop. (Continue is not used.)
- **Where it goes**: the clock's page of the MIDI window ("MIDI…" in the top
  bar) lists the MIDI outputs; the
  clock goes to the ones ticked, any number of them. None is ticked to begin
  with, so nothing is sent until you choose. A chosen output that is not there
  is opened when it turns up, and closed when it goes.
- **The followed deck** ("Follow" in the same window): Auto, deck A or deck B.
  Auto is the playing deck the crossfader favours; with one deck playing, that
  one. With both playing it goes over to the other deck only when the
  crossfader is clearly on its side (below 0.45 for A, above 0.55 for B), so a
  controller's crossfader resting at the middle, flickering by a step, does not
  send the clock back and forth. A deck counts only while
  it plays under its motor and has a beat grid. When another deck becomes the
  one followed, or the same deck comes back at another tempo (another track),
  the tempo glides to it (time constant 0.15 s) instead of jumping.
- **Taking the sampler off the clock**: unticking its output while it runs
  sends it Stop first. "Start on ONE" does nothing while no output is open.
  With no output open the clock's thread only keeps count; it is awake ahead
  of each tick only when there is somebody to send it to.
- **With no deck to follow** (paused, in a hand, no grid) the clock carries on
  at the tempo it had, so the sampler does not stutter. Before any deck has
  played, there is no clock. (Not built: an option to stop the clock when the
  deck stops.)
- **Start on ONE**: arms, and sends Start one tick before the followed deck's
  next ONE, so that the sampler's first step falls on it. If the sampler is
  already running it is stopped first, so the same button puts a sampler that
  has drifted off the bar back onto it. **Stop** sends Stop. Both can be mapped
  to a controller (`clock.start`, `clock.stop`). Closing the app while the
  sampler runs sends Stop.
- **Staying on the beat**: the ticks are steered onto the deck's beats (time
  constant 0.5 s). While the sampler is stopped, the clock is simply put where
  the beat is. While it runs, no tick is ever added or left out, because the
  sampler counts them: after a jump of the deck (a seek, a new track) the clock
  runs up to 3 % fast or slow until its ticks are on the nearest beat again,
  which takes up to 8 s for half a beat at 126 BPM. The bar is then wherever it
  falls: press "Start on ONE" again to put it right.
- **Offset** in milliseconds (on the clock's page), positive for a later sampler. The
  output delay the audio device reports is allowed for already: the engine's
  beat reports carry the moment they are heard. The offset is for the rest
  (the sampler's own reaction, the interface's MIDI delay), set by ear.
- Settings are kept in `clock.toml` in the settings folder:

  ```toml
  ports = ["M4"]
  offset_ms = 0.0
  master = "auto"     # or "a", "b"
  ```

**How it works.** After every buffer the audio callback puts up a report: each
deck's position in beats from a ONE, its beats per second, whether it plays
steadily, the crossfader, and the time that buffer's end will be heard
(`Shared::beats`, read without locks). The clock (`djane-midi/src/clock.rs`, plain
arithmetic, tested against simulated time) is an oscillator of its own: its
tempo is the followed deck's, taken over exactly, and its ticks are steered
onto the deck's beats gently. So the ticks stay even whatever the timing of the
reports: with the reports' times wrong by up to a millisecond either way, the
gaps between ticks vary by under 0.05 ms.

A thread with real-time scheduling on macOS, as audio threads have
(`clock_out.rs`; on Linux it is an ordinary thread so far), sleeps until a
millisecond before each tick and waits out the rest awake (by that reckoning
about 5 % of one processor core at 126 BPM; not measured), then sends at once.
A tick that is sent late keeps the time it was due, so that lateness never adds
up. A tick more than 250 ms overdue (the computer slept) is left out rather
than sent in a burst.

**Timing, measured.** At 126 BPM a tick is due every 19.84 ms; the goal is gaps
within 1 ms. `djane-cli clock-test` sends the clock out of a MIDI output and
times it coming back in:

- `clock-test --virtual` goes through a virtual port inside the computer. On
  this Mac, 20 s at 126 BPM: gaps off by 0.03 ms typically and 0.13 ms at
  worst, the tempo exact; with all twelve processor threads kept busy by other
  programs, 0.01 ms and 0.14 ms. (The first version, found out in milestone 9,
  fell 5 ms behind the beat on a busy machine and jumped back in 10 ms steps;
  see the checklist there.)
- `clock-test --out M4` needs a MIDI cable from the M4's MIDI OUT to its MIDI
  IN and measures the interface as well. **VERIFY**: not run yet. USB MIDI
  moves data once a millisecond at the least, so expect more than through the
  virtual port. If it is not good enough, the next thing to try is handing the
  system each tick ahead of time with the moment to send it (CoreMIDI
  timestamps; ALSA's queue on Linux).

`cargo run -p djane-midi --example pretend_sampler` is a pretend sampler (a
virtual MIDI port that prints the tempo it gets, and Start and Stop), for
trying the clock without hardware.

---

## 10. Library and playlists

- One root folder, set in settings. Scanned recursively on start; tags read once
  and cached in the app data directory, so later starts only look at changed files.
- Search: case- and accent-insensitive, every word must match somewhere in
  artist / title / album / file path. `bpm:120-128` filters on analysed tempo and
  `key:8A` on analysed key (both arrive with milestone 4, once tracks have been
  analysed).
  Results update per keystroke; an index of 50 000 tracks is searched in memory
  in well under a frame.
- The library is listed as artist, album, track, for a library too large to
  take in as one list (this was made for one of 23,475 tracks, some 2,300
  screens of rows). The folders say what is what, not the tags: every folder
  in the music folder is an artist, every folder with music below that is an
  album (`Album`, or `Album/CD1` for a folder in an album's folder), and the
  tracks are in the order of their files. Grouping by the artist tag took a
  compilation apart into as many artists as it has tracks, and an artist
  apart at every guest ("feat."); 789 folders had become 1,023 artists.
  - A heading has the number of tracks under it. An album's heading stands
    in from the left under its artist's, on a quieter band, and its tracks
    stand in as far as its name.
  - Files in an artist's folder itself are listed under the artist before
    the albums; files in the music folder itself come first of all, under
    "In the music folder itself".
  - A track's row has its title (from the tag; the file's name where there
    is none). After it, in grey: whose it is, where the folder's name does
    not say so (a folder of many artists), and the album, where the track is
    not under an album's heading.
  - Folders are sorted one by one, without regard to case and accents;
    folders that differ in nothing else are still two.
  - The list starts folded: the artists only, so that there is as little to
    scroll through as can be (789 rows where there are 23,475 tracks). A
    click on an artist lists the albums, folded; a click on an album lists
    its tracks. Opening one folds the one that was open, an artist as an
    album: one at a time. An artist with one album and nothing beside it is
    opened album and all. The heading stays where it is in the window; if
    what is under it does not all show from there, the list moves up just
    as far as it takes, at most until the heading is at the top. A click on
    an open heading folds it again.
  - The mark in front of "Library" lists all tracks under all headings, and
    folds them again. With all tracks listed, a click on a heading folds
    that one away and leaves the others.
  - The artist whose tracks are at the top of the list stays there as a
    heading while they go by underneath, until the next heading pushes it
    out. It names the album of the tracks below it, once that album's own
    heading has gone by.
  - What a search finds is listed in full, nothing folded, under the artists
    without the albums' headings between. An artist of whom it finds one
    track has it in one line, "Artist – Title" as the tags have it, on a
    heading's band: a search across many artists does not take two rows a
    track.
  - A strip of letters stands beside the list, `#` and A to Z. A click or a
    drag along it brings the first artist under a letter to the top; the
    letter the list is at is marked, letters without an artist are dim. Where
    the list is too low for all 27, every second or third letter is written
    and the others are dots.
  - The number of tracks is written with its thousands apart: "23,475", or
    "312 of 23,475" while a search leaves some out.
- **Sort** says what the list is sorted by, and so what its headings and the
  marks of the strip are. The order is remembered (`library_order`).

  | Order | Headings | Under a heading | Strip |
  |---|---|---|---|
  | Artist | the artists' folders, under them the albums' | in the order of the files | `#`, A to Z |
  | Album | the albums by their tag, with whose they are | in the order of the files | `#`, A to Z |
  | Newest | the months, the latest first | the latest file first | the years |
  | Tempo | every ten beats per minute, the slowest first | the slowest first | the tens there are |
  | Key | 1A, 1B, 2A … round the wheel | the slowest first | 1 to 12 |

  In the order by album, an album is the tracks with one album tag in one
  folder: a compilation is one album ("Various artists"), two "Greatest
  Hits" in two folders are two.
  Newest goes by the date of the file, which is all the library knows about
  when a track came into it. In the orders by tempo and by key the tracks
  that have not been analysed come last, under a heading and a `?` of their
  own. Headings fold in every order, and every order starts folded.
- **Fits** keeps only the tracks that go with the deck that is playing (the
  one the crossfader favours if both are): a tempo that can be met within the
  pitch range, as it is or at half or double time, and a key that mixes, which
  is what is marked green otherwise (section 8). Tracks that have not been
  analysed are left out; if the key of what is playing is not known, the
  tempo alone decides. The list follows the deck: the pitch fader, another
  track. While no deck plays, nothing is left out. What is left is listed as
  after a search, and a search can narrow it further.
- **Wide** gives the library most of the window's width: the two playlists
  stand one above the other at the left, as wide as they are otherwise, and
  the library has the rest, so that titles and albums can be read in full.
  It is remembered (`library_wide`).
- What is seldom needed is in the library's **More** menu: the music folder,
  Rescan, Analyse all. (They were buttons in the panel's first line, which
  has no room for them beside Fits, Sort and Wide.)
- Tempo, key and length stand in columns of their own, in the library and in
  the playlists, each set against its column's right-hand edge, so that they
  can be read down the list. A row that has nothing for the columns at their
  left-hand end (a track not analysed yet) gives that room to its name.
- Playlist A and Playlist B: add from search, reorder by drag, remove, load to
  deck, optional auto-load of the next track when a deck ends. Saved as
  `playlist-a.m3u8` / `playlist-b.m3u8`; any `.m3u8` can be opened or saved under
  another name.
- The lists' scroll bars have a strip of their own at the right, beside the
  rows' buttons, and are there whenever a list is longer than its panel. (At
  first they floated over the right-hand end of the rows and widened under the
  pointer, which got in the way of the B and × buttons.)
- The next track in each playlist is decoded ahead of time so loading is instant.
  Together with the two decks and a preview, up to five decoded tracks are held
  in memory, about 130 MB each for a six-minute track.
- Where things are kept: settings in `settings.toml`, the playlists, and the
  library index, under `~/Library/Application Support/djane` on macOS
  (`~/.config`, `~/.local/share` and `~/.cache` on Linux). `--data-dir` puts
  them all in a folder of your choice.

### Settings, and what is remembered

As built in milestone 9. The settings folder holds `settings.toml`, `midi.toml`
(section 5), `clock.toml` (section 9) and `keys.toml` (section 5).

`settings.toml` is written by the app and can be edited by hand; values out of
range are brought into range, a value that makes no sense (`buffer_frames =
-1`) is named in the library panel and keeps its default while the rest of the
file counts, and a file that cannot be read at all is reported and, before the
first change is written in its place, kept as `settings.toml.bad`. The same
goes for a playlist file, `midi.toml` and `clock.toml`. All of them are written
by way of a temporary file and are on the disk before the old file goes:

```toml
music_folder = "/Users/you/Music"
key_lock = true                # decks start with KEY on
key_lock_quality = "high"      # or "light"
output_device = "M4"           # left out: the system's default output
routing = "master+cue"         # or "decks", "stereo"
buffer_frames = 256            # 64, 128, 256, 512 or 1024
headroom_db = 0.0
cue_mix = 0.0
crossfader_curve = "blend"     # or "cut"
library_order = "artist"       # or "album", "newest", "tempo", "key"
library_wide = false           # true: the library wide, the playlists stacked
```

- Remembered from one run to the next without asking: the output device
  chosen in the top bar, the routing chosen in the settings window, the
  headroom, the cue/master mix, the crossfader's curve, what the library is
  sorted by and whether it is wide. (Not the crossfader's position, the levels, EQs or pitch:
  those start neutral.) They are saved a second after a change, and on closing.
- The settings window ("Settings…" in the top bar) has the rest: the music
  folder, whether decks start with KEY on, the key-lock quality (from the next
  start), the routing (at once; it was in the top bar until it was moved here,
  being something set once), the buffer size (at once, with a moment's
  interruption), the list of keys, and a button that shows the settings folder.
- A device or music folder given on the command line (`--device`, `--library`)
  is for that run only and is not written to the settings.

### When the audio device goes away

As built in milestone 9.

- An output device **chosen by name** (the M4) is waited for. If it is not there
  when the app starts, or is unplugged while playing, the top bar says
  `No sound: waiting for "M4"`, the app looks for it once a second, and opens
  it again when it is back. The decks do not run on without it: they carry on
  from where they were. Nothing is sent to another device meanwhile; to play on
  another one, choose it under Output.
- The output chooser offers the sound cards, each once, the ones with outputs
  for master and cue first. On Linux the system lists every way of reaching a
  card as a device of its own, all under the card's name (92 on the machine it
  was tried on, seven of them "M4, USB Audio"); kept are the cards themselves
  (`hw:` in ALSA's words: all channels, nothing in between), without the
  sockets for a screen that have no screen plugged in. The others can still be
  had by name with `--device` or in `settings.toml`. A card is one program's at
  a time there: while the system's sound plays on the M4, djane cannot have it,
  and the other way round; a card that is taken is listed as "in use".
- **"System default"** in the output chooser follows whatever the system's
  output is, also when that changes. That is for trying things at home, not for
  playing out: when an interface that was the system's default is unplugged,
  the sound moves to the laptop's speakers.
- A stream that stops asking for audio for 1.5 s without the system saying why
  is treated as gone, too.
- On closing, the app saves its settings, stops a sampler it started, and
  leaves the process at once. (Without that, macOS's window system now and
  then raised an error while the window was being taken down, which ended the
  app as a crash: 2 of 9 closes before, 0 of 20 after.)

### The app bundle (macOS)

`scripts/bundle-macos.sh` builds the release version and puts it into
`target/bundle/djane.app`, with an icon and signed for this Mac only;
`scripts/bundle-macos.sh --install` also copies it to `/Applications`. The
bundle is 19 MB and needs nothing but what macOS brings along. Started from
Finder or the Dock it uses the settings folder above. The icon is drawn by
`scripts/make-icon.py` (Python's standard library only).

### Look

One file, `crates/djane/src/theme.rs`, says how the app looks; the rest of the
code only says what is shown.

- Dark and flat: panels are soft-cornered cards on a darker background, without
  outlines; buttons and sliders are rounded, a shade lighter under the pointer.
- A button that is switched on lights up in its deck's colour (blue for A,
  orange for B) with dark text; where no deck applies, in a quiet slate. The
  level sliders are filled up to the handle in the deck's colour.
- The system's typeface where there is one (San Francisco on macOS; Inter or
  Noto Sans on Linux if installed), with the built-in fonts behind it for the
  characters it lacks. A font file is tried out on the side first, so one that
  cannot be used is passed over instead of stopping the app.
- The layout is as before; the library shows ten rows where it showed twelve,
  because controls have a little more air.

Checked from pictures (decks, mixer, lists, the three windows); not on Linux,
where only the fonts differ.

### Screen layout

```
┌──────────────────────────── DECK A ───────────┬──────────────────── DECK B ───────────┐
│ Artist – Title        8A  126.00 → 127.4 BPM  │ Artist – Title  11B  128.00 BPM       │
│ [overview waveform ─────────▮───────────────] │ [overview waveform ──▮──────────────] │
│ [zoomed waveform │ 1 │ 2 │ 3 │ 4 │ 1 │ …    ] │ [zoomed waveform  │ 1 │ 2 │ 3 │ …   ] │
│ ▶ CUE SYNC KEY ONE ◀grid▶  lvl ━●━  pitch ━●━ │ ▶ CUE SYNC KEY ONE lvl ━●━ pitch ━●━  │
│ EQ   low ━●━   mid ━●━   high ━●━             │ EQ  low ━●━  mid ━●━  high ━●━        │
├───────────────────────────────────────────────┴───────────────────────────────────────┤
│   blend|cut           A ━━━━━━━━━━━━━━━━●━━━━━━━━━━━━━━━━ B          headroom ━●━     │
│   headphones: cue ━●━ master      master meters                                       │
├──────────── PLAYLIST A ───────┬───────────── LIBRARY ─────────┬──────── PLAYLIST B ───┤
│ 1 Track …    126.0  8A  5:40  │ ▾ Library  search: ________   │ 1 Track … 128.0 11B   │
│ 2 Track …    124.5  7A  4:12  │ ▾ Artist                12  # │ 2 Track … analysing…  │
│                               │   ▾ Album                9  A │                       │
│                               │      Title    125.0 8B      B │                       │
└───────────────────────────────┴───────────────────────────────┴───────────────────────┘
```

The top bar has the output device, "Settings…" and "MIDI…" with its lamp, and
says in a word when the sampler is waiting for the ONE or running. The
crossfader sits in the middle of the mixer strip, under the gap between the
decks, with its curve to the left and the headroom to the right. "Start on
ONE" and "Stop" for the sampler are on the clock's page of the MIDI window, and
can be given to a controller button or a key.

---

## 11. Milestones

Each milestone ends with something that can be run and checked.

| # | Milestone | Done when |
|---|---|---|
| 0 | **Hardware spike** — workspace, `djane-cli devices`, `midi-monitor`, test tone per channel pair, play one MP3 | The M4 shows 4 outputs; a tone on 1/2 reaches the main speakers and a tone on 3/4 reaches the headphones on the mixer; the M4's MIDI ports are listed; touching the KP3 prints CC 12 / 13 / 92; the **VERIFY** items in sections 2 and 6 are answered |
| 1 | **Engine + minimal UI** — two decks, load/play/pause/seek, pitch (direct path), 3-band EQ, levels and meters, crossfader, cue bus with CUE and cue mix, three routing presets, overview waveform | Two tracks play at once into the master; crossfade by mouse; killing the low band on one deck removes its bass without a click; a deck with CUE on is heard in the headphones while crossfaded out of the master; no dropouts at 256 frames for 30 min |
| 2 | **Library + playlists** — scan, tags, search, two playlists, persistence, pre-decode of next track, audition on the cue bus | Find a track by typing, audition it in the headphones, add it to A or B, restart the app and the playlists are still there |
| 3 | **Analysis + sidecars** — beat/tempo analysis, key detection, sidecar read/write, beat grid on zoomed waveform, Set ONE and grid tools, key correction | Adding a track writes a sidecar with tempo and key; re-adding it is instant; synthetic click tracks are measured within ±0.05 BPM; generated chord progressions in known keys are identified; grid and key edits survive a restart |
| 4 | **Tempo and key match** — BPM and key in playlists, tempo-range and key-compatibility marks, SYNC with beat and bar alignment | SYNC brings two analysed tracks into step and they stay in step for a full minute; tracks compatible in key with the playing deck are marked |
| 5 | **Key-lock** — stretcher path, look-ahead feeding, path switching, KEY switch and default setting | At +6 % a test tone keeps its frequency; a click track through the stretcher stays within 1 ms of its grid over 5 min; toggling KEY while playing makes no click; both decks stretching fit in the 256-frame budget with margin |
| 6 | **Scratch by mouse/touchpad** — held/motor model, drag on waveform, nudge by scroll | Dragging is glitch-free forward and backward, with KEY on and off; release resumes cleanly |
| 7 | **MIDI in** — all input ports, hot-plug, MIDI-learn, KP3 preset, the pad modes | Crossfade and scratch from the KP3; unplugging it mid-play changes nothing audible |
| 8 | **MIDI clock** — clock thread, Start on ONE, followed deck, offset, `clock-test` | Sampler follows tempo changes and stays on the bar for 10 min; measured jitter under 1 ms |
| 9 | **Live-ready** — remembered settings, settings window, device-loss recovery, key map, `.app` bundle, Linux build | A full rehearsal set without touching the terminal; `cargo build` passes on Linux and the 4-channel output works there |

Milestones 0–2 give a usable player; 3–5 add the beat and tempo features; 6–8 add
performance controls. Milestone 0 should happen with the M4, the mixer and the
KP3 connected. Until then, the Soundflower 64-channel device already installed on
this Mac stands in as a 4-channel output for routing tests.

### Milestone 0 checklist

Built and checked on this Mac:

- [x] Workspace with `djane-analysis` (decoder) and `djane-cli`
      (`devices`, `tone`, `play`, `midi-monitor`); 18 tests pass.
- [x] The M4 is seen as a 4-output device (44.1 to 192 kHz) with one MIDI input
      and one MIDI output.
- [x] Tones and MP3 playback run on a chosen output pair without stream errors
      (checked on the silent Soundflower device).
- [x] MP3 decoding trims encoder delay (a one-second file decodes to exactly one
      second) and matches ffmpeg's level reading. A 6-minute MP3 decodes in about
      half a second here, so loading a track is close to instant.

Confirmed by ear at the hardware (2026-12-21):

- [x] `tone --device M4 --out 1/2` is heard on the main speakers, and the M4's
      big knob changes its volume.
- [x] `tone --device M4 --out 3/4` is heard in the headphones on the mixer, and
      not on the main speakers. Turn that mixer channel down first: 3/4 is at
      full level.
- [x] **VERIFY** (section 6): turning the M4's big knob does not change the
      level of the 3/4 tone.
- [x] `play <some.mp3> --device M4 --out 1/2 --rate 44100` plays cleanly; note the
      "stream errors" count at the end.

Still open, waiting for the KP3 (`cargo run -p djane-cli -- …`):

- [ ] `midi-monitor` prints CC 12 / 13 / 92 when the KP3's pad is touched
      (KP3 MIDI OUT into the M4's MIDI IN).
- [ ] **VERIFY** (section 2): with the KP3 on USB, a KP3 port shows up in
      `devices`.

### Milestone 1 checklist

Built and checked on this Mac:

- [x] `djane-engine`: two decks, speed control, 3-band EQ, levels, crossfader with
      blend and cut curves, cue bus with cue/master mix, headroom, three routings,
      meters and clip detection. 33 tests render it into memory, among them:
      unity playback reaches the master bit for bit; play, pause, seek, load, EQ
      kill and a slammed crossfader produce no clicks; a cued deck that is faded
      out of the master is on outputs 3/4 at full level.
- [x] `djane-audio` runs the engine on a real output stream at 256 frames.
- [x] `djane-cli mix A.mp3 B.mp3`: both decks through the engine with a crossfader
      sweep, no UI. On the silent Soundflower device: no stream errors, load
      under 5 % of the time available.
- [x] `djane`, the app: device and routing choice, two decks with overview
      waveform, play/pause, CUE, load (button, drag and drop, or files on the
      command line), pitch ±8 %, EQ with kill buttons, level and meters; mixer
      strip with crossfader, curve, headroom, cue mix, master meters and clip
      lamp. Window layout checked from a screenshot; the app starts and keeps
      running.

Confirmed by hand at the hardware (2026-12-21, `cargo run -p djane -- a.mp3 b.mp3`):

- [x] Two tracks play at once on the main speakers; the crossfader blends them.
- [x] Every control does what its label says: play/pause, click and drag in the
      waveform, pitch, the three EQ bands and their kill buttons, level,
      crossfader curve, headroom.
- [x] Killing the low band on a playing deck removes its bass without a click.
- [x] A deck with CUE on is heard in the headphones while crossfaded out of the
      speakers; the cue/master slider blends the speakers' sound in.

Still open:

- [ ] 30 minutes of two decks playing on the M4: the status line shows no
      dropouts.

Not in this milestone, by design: beat grid and zoomed waveform (3), sync (4),
key-lock (5), scratch (6), MIDI (7), remembered settings and key map (9).

### Milestone 2 checklist

Built and checked on this Mac:

- [x] `djane-library`: finds MP3s under the music folder (hidden files and
      folders skipped), reads tags, keeps an index so only new and changed files
      are read again, searches without regard to case and accents, reads and
      writes `.m3u8` playlists, keeps settings. 27 tests against a generated
      music folder.
- [x] Engine: an audition player that plays on the cue bus only (2 more tests).
- [x] App: library panel with search between the two playlist panels; add to
      playlist A or B; load, preview and remove per row; Load next and Auto;
      open and save playlist files; the next entry of each playlist is decoded
      ahead of time; playlists and the music folder are remembered.
- [x] Tested without a mouse, by driving the panel with simulated keys: search
      by typing, arrows, Enter and Shift+Enter add to the playlists; playlist
      edits (add, insert, reorder, move across, remove) are written to disk and
      are back after a restart.
- [x] Layout checked from a screenshot; the app starts and keeps running.

Confirmed by hand (2026-12-21; `cargo run -p djane`, then Folder… to choose the
music folder):

- [x] The first scan of the real music folder finishes and shows the tracks;
      note roughly how long it takes and how many tracks there are.
- [x] Typing finds tracks; the A and B buttons add them to the playlists.
- [x] The headphone button on a row previews it in the headphones only; the
      strip above the results stops it and moves through it.
- [x] Load, double-click and Load next put playlist entries on the deck; with
      Auto on, the next entry is loaded when a track has played to its end.
- [x] Drag and drop: library rows onto a playlist or a deck; playlist rows to
      reorder, onto the other playlist, onto a deck.
- [x] After quitting and starting again, the playlists and the library are back.

### Milestone 3 checklist

Built and checked on this Mac:

- [x] Tempo and beat grid: generated click tracks at four tempi and three sample
      rates are measured within 0.05 BPM with the grid within 4 ms of the
      clicks; the grid lands on kicks, not off-beat hats; a tempo change gives
      two segments; a silent intro does not disturb the grid.
- [x] ONE: found on a generated drum pattern that starts with a two-beat pickup.
- [x] Key: generated chord progressions in all 24 keys are identified, also when
      tuned a third of a semitone off, and with drums on top.
- [x] Sidecars: written next to the track, reused without analysing again,
      corrections kept through re-analysis and through a changed file, a
      read-only folder falls back to the cache folder, a damaged sidecar is
      replaced. An MP3 is analysed end to end (125 BPM, ONE, A minor).
- [x] `djane-cli analyze <files or folders>` with `--dry-run`, `--afresh`,
      `--limit`. A dry run over 40 real tracks: see section 7.
- [x] App: tracks in the playlists are analysed in the background on a
      low-priority thread and show tempo and key; a deck shows tempo and key
      (following the pitch control) and a zoomed waveform with numbered beat
      lines; grid tools and key list on each deck save to the sidecar.
      Checked from a screenshot; the app starts and keeps running.

Confirmed by hand (2026-12-21). The "1" was on the right beat for 5 tracks of 6.
The ONE button had to be clicked slightly early: it acted when the mouse button
was let go; fixed at the start of milestone 4 (it now acts on the press, and
allows for the output delay).

- [x] On a few tracks you know: is the tempo right, and do the beat lines in the
      zoomed waveform sit on the kicks, at the start and near the end?
- [x] How often is the "1" on the right beat? Does ONE fix it, and is the fix
      still there after loading the track again?
- [x] The grid tools do what they say: ◀ ▶ (with and without Shift), ½, ×2, ÷2,
      Tap, beats per bar.
- [x] The key list changes the key, and the change is still there after loading
      the track again.
- [x] Adding tracks to a playlist shows "analysing…" and then tempo and key;
      playback does not stutter meanwhile.

Still open, put off:

- [ ] For tracks whose key you know: how often is the key right?

Not in this milestone: tempo and key in the library list and the `bpm:` and
`key:` search filters (4), applying the stored gain, `djane-cli sidecars`.

### Milestone 4 checklist

Built and checked on this Mac:

- [x] Engine: beat grids per deck, SYNC and Hold. 13 tests render it into
      memory: tempo matched exactly, bars lined up, the jump is the short way
      and does not click, half and double tempo are matched as such, different
      bar lengths are lined up beat to beat, two synced decks are within a
      thousandth of a beat after a minute, a held deck follows speed and tempo
      changes and starts in step.
- [x] End to end: two generated drum tracks at 125 and 128 BPM are analysed,
      synced, and their drum hits in the rendered audio fall within 4 ms of
      each other (typical case).
- [x] The ONE and Tap buttons act on the press (tested with a simulated mouse)
      and allow for the output delay.
- [x] Marks, filters and sorting: tested as logic and against the test library.
- [x] Layout checked from a screenshot; the app starts and keeps running.

Confirmed by hand (2026-12-21):

- [x] SYNC on a playing deck: both tracks play in step at once, and stay so for
      a minute or more. Try a pair whose grids you trust.
- [x] Is "in step" also in step by ear, or does one deck sound slightly early or
      late? (That would point at the grids, or at the grid's position on the
      kick; ◀ ▶ on one deck and SYNC again should cure it.)
- [x] Hold: the held deck follows when the other deck's pitch is moved, and
      starts in step when Play is pressed.
- [x] The ONE button now takes effect when pressed on the beat, without having
      to be early. The beat lines cross the red playhead when the beat is heard.
- [x] With a deck playing, tempi and keys that go with it turn green in the
      playlists and the library.
- [x] `bpm:120-128` and `key:8A` in the search field; Sort by tempo and Sort by
      key in a playlist's File menu.
- [x] Analyse all, on the real library: note how long it takes, and whether
      playback is disturbed while it runs.

Not in this milestone: key-lock (5), so a synced track still changes pitch with
its tempo.

### Milestone 5 checklist

Built and checked on this Mac:

- [x] A 440 Hz tone keeps its pitch within 1 Hz at +6, −6, +16 and −16 %, at
      full level, while the playhead moves at the set speed; also for a track
      at another sample rate than the device.
- [x] A click track at +6 % stays within 1 ms of its place over five minutes.
- [x] At original speed, key-lock passes the track through bit for bit.
- [x] No click when KEY is switched while playing, when the pitch control is
      moved away from zero and back, on pause, seek and play; full level from
      the first moment after a jump.
- [x] Both decks stretching fit in the 256-frame budget (figures in section 4);
      no dropouts in a one-minute run on the silent test device.
- [x] KEY button on each deck; the deck title and the green key marks no longer
      shift the key when key-lock is on.

Confirmed by ear on the M4 (2026-12-21); the highest load seen was 25 %.

- [x] With KEY on, a pitched track sounds in its original key, and good enough:
      listen for smeared drums, warbling on held notes, a hollow sound.
      Try ±4 %, ±8 % and ±16 %.
- [x] Compare `key_lock_quality = "high"` and `"light"` (edit `settings.toml`,
      restart) on the same track.
- [x] Switching KEY while a track plays, and moving the pitch control through
      zero, are free of clicks and jumps.
- [x] SYNC with KEY on: the decks are in step and each keeps its key.
- [x] The status line shows no dropouts with both decks playing pitched with
      KEY on; note the load figure.

### Milestone 6 checklist

Built and checked on this Mac:

- [x] Under a hand moving at a steady speed (0.5×, 1×, 2×, backward 1× and
      1.7×) the pitch is what that speed gives and steady: no cycle of a test
      tone more than 2 % longer than another, with reports arriving sixty times
      a second at uneven moments.
- [x] Grabbing stops the record and letting go starts it again without a step
      in the sound; quick strokes back and forth are smooth.
- [x] Scratching a stopped deck sounds, and leaves it stopped. The ends of the
      track stop the hand.
- [x] With KEY on: an octave up at double speed under the hand, back in key
      after release, no clicks either way.
- [x] Nudge changes the tempo by the bend and goes away again; with KEY on it
      leaves the pitch alone.
- [x] Sync hold: a held deck is left to the hand and rejoins; a nudged held
      deck stays where it was put.
- [x] The mouse: a simulated press, drag (also off the waveform) and release are
      seen as such; the drag maps to the right position.

First try by hand (2026-12-21): one-finger scratching is good. Two things
were wrong and have been changed: a synced deck was out of step after a
scratch (it now goes back to where it would have been), and two-finger
scrolling had no noticeable effect (it bent the speed by about 2 % for a
fraction of a second; it now moves the deck by 2 ms per point scrolled).

Scratching confirmed by hand (2026-12-23), by mouse drag and by two fingers up
and down on the trackpad.

- [x] Press and drag on the zoomed waveform: the waveform follows the pointer,
      and the sound follows without zipper noise, forward and backward, slowly
      and fast.
- [x] Is the 40 ms between hand and sound acceptable? (It can be shortened at
      the risk of roughness when the window draws slowly.)
- [x] Letting go resumes cleanly, on a playing deck and on a stopped one.
- [ ] The same with KEY on and the pitch control away from zero.
- [ ] After SYNC (with or without Hold), scratch a deck and let go: it is back
      in step at once, without a click.
- [ ] A deck that is not in step with the other carries on from where it was
      let go.
Still open: the three unticked items above, which were not mentioned when
scratching was confirmed, and the nudge, which was reworked after the first try
and not tried again:

- [ ] Two-finger scrolling over the zoomed waveform nudges: direction and
      strength feel right, the deck follows the fingers and stops when they
      stop. On a stopped deck it moves the playhead. (The first version worked
      but took long to catch up after letting go; reworked.)
- [ ] With Hold on, a nudge stays where it is put.
- [x] Two fingers up and down over the zoomed waveform scratch: the record is
      grabbed when the fingers start to move, follows them, is held while they
      rest, and is let go when they lift. Does 4 ms per point feel right, and is
      up the right way round?
- [ ] A sideways stroke that wanders a little up or down stays a nudge, and the
      other way round.

### Milestone 7 checklist

Built and checked on this Mac, without MIDI hardware:

- [x] `djane-midi`: messages, the mapping and its file, the pad's modes, the
      router, the listener. 21 unit tests.
- [x] Three tests with a virtual MIDI port standing in for a controller, through
      the system's MIDI service into a real engine: the pad's X moves the
      crossfader (the right deck is heard at each end), a finger sliding half
      the pad moves the record half the pad's width (within 10 ms of track), a
      controller is found when plugged in, dropped when pulled out, found again,
      and a record held by a finger is let go when the controller is pulled out.
- [x] The same through the app, with the pretend controller and pictures of the
      window (silent Soundflower device, test data): the port is listed next to
      the M4's, the lamp lights, the crossfader slider goes where the pad's X
      is; a mapped key steps the pad mode to Scratch A, and a slide of 87 steps
      moves deck A's playhead by 0.3 s (0.31 s expected at 133.5 BPM); Learn
      gives the moved control to the chosen entry, takes it from the one that
      had it, and writes `midi.toml`.
- [x] The mapping window and the new line in the mixer strip fit the window;
      the mapping window opens clear of the pad buttons.
- [x] 230 tests pass in the workspace; clippy is clean.

- [x] Ten mapped controls tried through the app the same way, all with the
      expected result on screen: play, pitch (hard right gives +8.00 %), level
      and EQ low on deck A; CUE, KEY, kill high and EQ mid (middle step stays
      flat) on deck B; cue mix; headroom (middle gives −6.0 dB).

Not tried through the app: SYNC, Hold and "load next" from a controller. What
the window does with a mapped control (`midi_control` and `midi_press` in
`app.rs`) has no automated test; the pictures above are its only check.

Open, needs the KP3 (KP3 MIDI OUT into the M4's MIDI IN):

- [ ] The MIDI window ("MIDI…" in the top bar) says "Listening to: M4" and
      the lamp next to the button lights when the pad is touched. If not, `djane-cli midi-monitor` shows what the KP3 sends, and
      the mapping can be learned to match.
- [ ] Crossfade mode: the pad's X is the crossfader, left is deck A, and it
      feels immediate.
- [ ] Scratch A / B: the record follows the finger, right is forward; lifting
      the finger lets go and a playing deck carries on (or returns in step).
- [ ] Is one beat per pad width right? ("Pad width when scratching" in the
      mapping window.) Is the 30 ms between finger and sound acceptable?
- [ ] Y in scratch mode: the bottom of the pad cuts the scratched deck. Useful,
      or better off?
- [ ] Learn a KP3 button for "Pad mode: next", and the level slider or a knob
      for something; restart the app and they are still mapped.
- [ ] Pull the KP3's MIDI cable (or the M4's USB) while playing: the music
      carries on; plug it back in and the pad works again within a second.

### Milestone 8 checklist

Built and checked on this Mac, without a sampler:

- [x] The engine reports its decks' beats with the time they are heard; tested
      with an engine rendering offline.
- [x] The clock's arithmetic, against simulated time (12 tests): ticks 24 to
      the beat and on the beat to a microsecond; the offset; a tempo change
      followed with the ticks within 1 ms of the beat throughout; reports with
      wrong times; a paused or scratched deck; Start one tick before the ONE;
      Start waiting for a deck to play; a jump of the deck glided out with no
      tick lost while the sampler runs, taken at once while it is stopped; the
      followed deck and the glide between two; no burst after a stall.
- [x] End to end with a virtual MIDI port as the sampler and an engine playing
      in real time: 3 s of ticks at 126 BPM with the mean gap right to 0.2 %
      and every tick within 3 ms of the beat's 24ths (measured: worst gap off by
      0.6 ms under a test run's load); the first tick after Start within 3 ms of
      the deck's ONE (measured: 0.08 ms); Stop; Stop when the clock is shut down
      while running; an output chosen before it exists is opened when it turns
      up, closed when it goes or is no longer chosen.
- [x] `clock-test --virtual`, 20 s at 126 BPM, run twice: gaps off by 0.03 ms
      typically, 0.23 and 0.26 ms at worst; all within 1 ms.
- [x] Through the app with the pretend sampler and the pretend controller
      (silent Soundflower device, test data): the sampler gets 133.47 BPM while
      deck A (133.48) plays, Start after "Start on ONE", 144.15 BPM after the
      pitch goes to +8 %, Stop after "Stop", and Stop when the app's window is
      closed while it runs. The strip shows tempo, deck and state; the clock
      window lists the outputs, with a chosen one that is missing marked.
- [x] The two windows (Mapping, Clock) open below the mixer strip.
- [x] 250 tests pass in the workspace; clippy is clean.

Not checked: whether Start lands on the ONE as heard. The tests check it
against the time the engine says the ONE is heard; whether that is the moment
it reaches the ears through the M4 is for the ears (and the offset).

Open, needs the sampler (M4 MIDI OUT to the sampler's MIDI IN, sampler set to
follow external clock):

- [ ] "MIDI…", page "Clock": tick the M4. The sampler shows the deck's tempo
      and follows the pitch control.
- [ ] "Start on ONE" with a deck playing: the sampler starts on the deck's
      ONE. Set the offset until a sampler kick sits on the deck's kick.
- [ ] It stays on the beat and on the bar for 10 minutes.
- [ ] Pause the deck, or scratch it: the sampler carries on.
- [ ] Crossfade to the other deck at another tempo (Follow: Auto): the sampler
      glides to the new tempo.
- [ ] Jump in the track while the sampler runs: it comes back onto the beat
      within some seconds. Is that glide (3 %) right, or should it be faster?
- [ ] `cargo run -p djane-cli -- clock-test --out M4` with a MIDI cable from
      the M4's MIDI OUT to its MIDI IN (sampler unplugged): gaps within 1 ms?

### Milestone 9 checklist

Built and checked on this Mac:

- [x] Settings are remembered: started from a prepared `settings.toml` and no
      command-line options, the app opens the named device (the silent
      Soundflower device, not the system's default), with the routing, buffer
      size, headroom, cue mix, curve and key-lock quality from the file
      (picture). Values out of range are brought into range; a music folder or
      device given on the command line is not written to the file (tests, and
      the file compared after runs).
- [x] The settings window fits the window and shows what is in force (picture).
- [x] A remembered device that does not exist: `No sound: waiting for "…"`, the
      app runs, and the remembered name is kept (picture, file).
- [x] The device goes away while a deck plays, and comes back: tried for real
      with a temporary audio device (an "aggregate device" on top of
      Soundflower, made and removed by a small program) that was removed for 4 s.
      The app reported it gone at once, was running on it again within a second
      of its return, and the deck carried on from where it had stopped: the
      playhead stood at 0:06.2 about twelve seconds after play was pressed, so
      it had not run on while the device was away. The system's default output
      (the M4) was not touched by this: checked before and after.
- [x] The watchdog for a stream that goes quiet: a test with simulated time.
- [x] The crash on closing: 2 of 9 closes ended in a crash report before
      (17 reports had collected since 21 December, one of them after a
      56-minute session, which will have been yours), 0 of 20 after the app was
      made to leave at once.
- [x] Keys: 7 tests (the keys file with its mistakes, matching key events, a
      held key acting once, typing collected) and one of typing into the search
      with the cursor ending up after the text. `keys.toml` is written with its
      instructions on first start. "Set the ONE" tried through the app from the
      pretend controller: the grid's ONE moved to the beat at the playhead.
- [x] The bundle: `scripts/bundle-macos.sh` builds `djane.app` (19 MB, only
      system libraries, valid `Info.plist`, signed ad hoc); started the way
      Finder starts it, on the silent device with a test settings folder, it
      runs (1 to 6 % of a processor core when idle in two tries, 220 to 230 MB
      with one track loaded).
- [x] Linux (Debian 12 in a virtual machine, Rust 1.93.1): the workspace
      builds, 260 tests pass, clippy is clean; a build with only `pkg-config`,
      `libasound2-dev` and `libclang-dev` added to a Rust installation passes
      too. The app starts under a virtual display with software drawing: the
      window draws as on the Mac, a track loads and gets the same tempo and key
      (125.00 BPM, 8A), and the missing sound and MIDI are reported, not fatal
      (picture). Two faults found this way are fixed: sidecar numbers changing
      in their last digit when read back, and two tests that assumed more than
      a container gives.
- [x] Linux with sound and MIDI (Zorin OS 18, Rust 1.93.0, the M4 plugged in;
      25 December): the workspace builds, 301 tests pass, among them for the
      first time on Linux the five that go through the system's MIDI, clippy
      is clean. `djane-cli devices` lists the M4 with four outputs and its MIDI
      port; the app starts on the silent device. Two faults found this way are
      fixed: of a track's two sidecars the older one was read when both were
      written within a few milliseconds (files get the same time there), and
      MIDI ports went by names with the system's numbers in them (section 5),
      with the app's own listening ports offered as outputs for the clock.
      Where only the libclang library is installed and not `libclang-dev`, the
      build stops at `stddef.h`; it passes with
      `BINDGEN_EXTRA_CLANG_ARGS="-isystem /usr/lib/gcc/x86_64-linux-gnu/13/include"`.
- [x] The output chooser on Linux: 6 devices to choose from where there were
      92 (section 10), the M4 first; `--device M4` finds it, which it did not
      while seven devices had that name; the M4 stays in the list while djane
      plays on it. Tried with the app started on the M4, without sound.
- [x] The MIDI clock on a busy machine (found while the Linux build kept this
      Mac busy): the ticks fell some 5 ms behind the beat and jumped back in
      steps of 10 ms. Fixed (section 9), with a test of the arithmetic, and
      measured again: 0.14 ms at worst with every processor thread busy.
- [x] 260 tests pass on the Mac; clippy is clean.

Not checked:

- Real key presses (the tests feed key events to the window's code; nothing
  pressed keys on the keyboard).
- The bundle started by double-click with your own settings and the M4.
- On Linux: sound (ALSA, the M4's four outputs), MIDI, a real screen and
  graphics card, the trackpad. Two-finger scratching needs the system to say
  when fingers touch and lift; where it does not, two fingers nudge and do not
  scratch. The clock's thread has no raised priority there yet.

Open, for you:

- [ ] Choose the M4 under Output once; quit and start again: it is back on the
      M4 with the routing and mixer settings as you left them.
- [ ] Pull the M4's USB cable while a deck plays: `No sound: waiting for "M4"`.
      Plug it in: sound within a second or two, the deck carrying on. (The
      clock's and the KP3's MIDI go through the M4 too, and should return with
      it.)
- [ ] The keys: Ctrl+Q / Ctrl+U play, and so on (table in section 5); typing a
      track's name anywhere finds it. Are the keys the right ones for your
      hands? They are in `keys.toml` ("Show folder" in the settings window).
- [ ] `scripts/bundle-macos.sh --install`, then start djane from Launchpad or
      the Dock and play a rehearsal set without the terminal.
- [ ] Closing the app no longer brings up a crash report.
- [ ] On a Linux machine, if you want one as a spare: `sudo apt install
      pkg-config libasound2-dev libclang-dev build-essential`, `cargo run
      --release -p djane`, and the M4's four outputs with "Master 1/2 + cue 3/4".

### The audit of 24 December

The whole app was read for faults, and the ones found were fixed. What changed
for the person playing:

- **Hold stays on.** The pitch control rounded a speed set by SYNC to its two
  decimals and sent that back as if the user had moved it, which ends a hold
  and puts SYNC slightly off. It shows with two tracks of different tempo;
  two of the same tempo, or a pair whose matched speed happens to be a whole
  hundredth of a per cent, pass.
- **A playing deck takes no track.** Loading stops a deck, so the Load buttons
  are off while it plays, and a double-click, key, controller button or
  dropped file is turned away with a word on the deck. A track that was asked
  for earlier and comes out of decoding later no longer replaces what was put
  on the deck after it.
- **Quitting asks first** while a deck plays (section 5).
- **File dialogs do not hold up the window**: controller buttons, a lost audio
  device and the next track of a playlist are attended to while one is open.
- **Two fingers in a window lying over a waveform** scroll that window and do
  not scratch the deck underneath.
- **The grid's ◀** no longer puts the bars off by a beat when it moves the
  first beat to before the start of the track.
- **Bad files do less harm**: a tempo of 0 in a sidecar could hold up the
  audio for good on SYNC; a value that is no number (a pad width of `nan` in
  `midi.toml`) could silence a deck until the next start; a music folder that
  is not there emptied the library's index. See also sections 7 and 10.
- **Playlists**: "Undo" in the File menu brings back a list that was cleared,
  replaced, sorted or had an entry removed. Lists that are not UTF-8 open.
- **Analysis can be paused** from the top bar while tracks are waiting.
- **A device asked for by part of its name** (`--device motu`) is found again
  after it was unplugged.

Not changed, and worth knowing: buttons on a controller other than the pad
and the crossfader are acted on once per frame of the window; a deck's
half-beat shift and ÷2 go by the tempo of the longest stretch in a track whose
tempo changes; the command-line tool has its own small device layer next to
the app's.

To check by hand:

- [ ] Hold, with two tracks of different tempo: the button stays lit, the held
      deck follows the other's pitch control, and moving its own ends the hold.
- [ ] SYNC, same pair: in step after five minutes, not only after one.
- [ ] ⌘Q and the red button while a deck plays: the question comes, "Keep
      playing" keeps playing, "Quit" quits. With both decks stopped: quits at
      once. Is anything missed from the menu bar's menu (it is gone)?
- [ ] "Load…" on a deck, "Folder…", and a playlist's "Open…" and "Save a copy
      as…": the dialog comes up, the waveforms keep moving behind it, and what
      is chosen is taken.
- [ ] A double-click in the playlist of a playing deck: turned away, with
      "Playing: stop the deck…" on the deck, and the playlist's marker stays.
- [ ] Two fingers on the trackpad over the settings window where it covers a
      waveform: the deck does not move.
- [ ] By ear, on a track with bright cymbals: after a click in the overview the
      top end is as it was before.
- [ ] `djane --device motu`, pull the M4's cable, plug it in again: the sound
      is back within a second or two.
- [ ] With the KP3 and the sampler: unticking the clock's output while the
      sampler runs stops it; a finger on the pad while "Learn" is clicked lets
      the record go.
- [ ] On Linux: `cargo build --release -p djane --features realtime` (needs
      `libdbus-1-dev`), and whether the sound holds on a busy machine.

### Testing

- `scripts/check.sh` runs what should hold before a change is kept: no
  warnings, all tests, and the release build and the build with pictures,
  which an ordinary build does not try.

- Engine: rendered offline in unit tests — unity-speed playback with flat EQ is
  bit-exact, EQ band response and kill depth, crossfader curves, scratch follower,
  routing table, key-lock pitch and timing.
- Analysis: generated click tracks and drum patterns at known tempi, including a
  tempo change and an offset ONE; generated chord progressions in known keys,
  including one tuned away from 440 Hz. No copyrighted audio in the repository.
- Generated audio only proves the analysis is wired correctly. How well tempo and
  key detection do on real music is judged on your library, by spot-checking
  tracks whose tempo and key you know.
- MIDI in: the router and the pad are tested with hand-written messages; the
  listener with a virtual MIDI port, which goes through the system's MIDI
  service (those tests pass without doing anything where there is none).
- MIDI clock: the arithmetic is tested against simulated time, the thread with
  a virtual MIDI port and an engine playing in real time; how evenly the ticks
  arrive is measured by `clock-test`.
- A 30-minute soak run (two decks, analysis running in the background) before
  each milestone from 1 onward is called done.

---

## 12. Risks

| Risk | Mitigation |
|---|---|
| Two decks summed in the app, or a boosted EQ band, clip the master output | Automatic gain per track, master headroom trim, clip indicator |
| Key detection is wrong on some tracks | Confidence shown; one click to correct, and corrections are protected in the sidecar; most misses are to a compatible key |
| Key-lock costs too much CPU in the audio callback on this 2018 laptop | Measured in milestone 5: it fits, with the worst buffer at half the time available. The "light" setting halves that again |
| Key-lock artefacts on drums at large tempo changes | KEY is per deck and one key press away; default range stays ±8 % |
| The stretch wrapper crate is young (0.1.x) and needs libclang to build | It exposes what is needed; the C++ library is header-only, so a thin binding of our own is the fallback |
| Beat detection is wrong on live drummers, rubato, sparse intros | Grid tools are first-class, edits are protected in the sidecar, confidence is shown so doubtful tracks are visible before a set |
| Automatic ONE is wrong | Treated as a guess; one key press fixes it permanently |
| MIDI clock jitter | Measured through a virtual port: 0.14 ms at worst, also on a busy machine. Through the M4 still to be measured, with OS-scheduled sending as the fallback |
| Scratch feels coarse over 7-bit MIDI | Damped follower; pad-width setting trades range for resolution |
| Background analysis steals CPU during a set | Low priority, one track at a time, and a Pause button in the top bar while tracks are waiting |
| Memory with long tracks (a 60-min mix is about 1.2 GB decoded) | Store such tracks as 16-bit, or refuse scratch beyond a length limit and stream instead |

---

## 13. Decisions

Settled:

- Audio interface: MOTU M4, outputs routed through a mixer.
- Default routing: "Master + cue" — master on out 1/2 with the M4's big knob as
  main volume; cue on out 3/4 into the mixer, headphones on the mixer. The M4's
  headphone socket is not used.
- Controller: Korg KP3.
- Key-lock: included, switchable per deck, on by default.
- EQ: 3-band per deck, in the app.
- Key detection: included, stored in the sidecar.
- Sidecar files: hidden, `.Song.mp3.djane.json`.

Assumed until said otherwise:

- Key-lock uses the library's standard setting ("high"); "light" is a setting.
