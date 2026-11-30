//! H.264 through this machine's backends and back. Each test skips, with the
//! reason printed, where the machine has no H.264 encoder or decoder (a Linux
//! box without OpenH264 or with one too old to decode, a Windows image
//! without Media Foundation's transforms), unless `DEVLANES_REQUIRE_H264`
//! names the missing side, and fails when a codec takes longer than
//! [`TIMEOUT`].

use std::fmt::Debug;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use devlanes_gui_codec::{
    CodecError, DecoderBackend, EncodeParams, Encoded, EncoderBackend, Frame, Packet, VideoDecoder,
    h264,
};
use devlanes_gui_host::pattern::{GRID_COLUMNS, GRID_ROWS, cell_centre, draw_grid, grid_colour};
use devlanes_gui_proto::Size;

/// How long one test may take with a real codec.
const TIMEOUT: Duration = Duration::from_secs(120);

/// How far a channel of a grid cell's centre may be off after H.264: flat
/// areas come back close to exact, so more means a colour conversion bug.
const GRID_TOLERANCE: u8 = 8;

/// Whether the centre of every cell of `frame` has the grid's colour within
/// [`GRID_TOLERANCE`].
fn shows_grid(frame: &Frame) -> bool {
    let size = Size::new(frame.width(), frame.height());
    (0..GRID_ROWS).all(|row| {
        (0..GRID_COLUMNS).all(|column| {
            let centre = cell_centre(column, row, size);
            let (x, y) = (centre.x as u32, centre.y as u32);
            let at = x as usize * 4;
            let Some(&[b, g, r, _]) = frame.row(y).and_then(|p| p.get(at..at + 4)) else {
                return false;
            };
            let [wr, wg, wb] = grid_colour(x, y, size);
            [(r, wr), (g, wg), (b, wb)]
                .iter()
                .all(|(got, want)| got.abs_diff(*want) <= GRID_TOLERANCE)
        })
    })
}

/// Skips for a missing `side` (`encode` or `decode`), printing why, or fails
/// where CI set `DEVLANES_REQUIRE_H264` to a list naming it, such as
/// `encode,decode`, since the codec must be there.
fn skip(side: &str, why: impl Debug) {
    let required = std::env::var("DEVLANES_REQUIRE_H264").unwrap_or_default();
    assert!(
        !required.split(',').any(|s| s.trim() == side),
        "H.264 {side} is required here: {why:?}"
    );
    eprintln!("skipped: no H.264 {side} here: {why:?}");
}

/// The committed stream: three length-prefixed access units of the grid at
/// 160x90, a keyframe with its parameter sets and two predicted frames.
fn fixture() -> Vec<&'static [u8]> {
    let mut rest = &include_bytes!("../fixtures/grid-160x90.h264")[..];
    let mut units = Vec::new();
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let (unit, next) = after.split_at(u32::from_be_bytes(*length) as usize);
        units.push(unit);
        rest = next;
    }
    units
}

/// Runs `test` on a thread of its own, failing when it takes longer than
/// [`TIMEOUT`]: an OS codec can hang in a driver.
fn bounded(test: impl FnOnce() + Send + 'static) {
    let (done, finished) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        test();
        let _ = done.send(());
    });
    match finished.recv_timeout(TIMEOUT) {
        Ok(()) => thread.join().expect("the test thread"),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            // The test panicked; its panic is the failure.
            if let Err(panic) = thread.join() {
                std::panic::resume_unwind(panic);
            }
        }
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the codec took more than {TIMEOUT:?}"),
    }
}

/// Every encoder of this machine with its decoder, or none with the reason
/// printed.
fn codecs() -> Vec<(Arc<dyn EncoderBackend>, Arc<dyn DecoderBackend>)> {
    let found = h264();
    if found.encoders.is_empty() {
        skip("encode", &found.encode);
    }
    let Some(decoder) = found.decoders.first().cloned() else {
        skip("decode", &found.decode);
        return Vec::new();
    };
    found
        .encoders
        .into_iter()
        .map(|encoder| (encoder, decoder.clone()))
        .collect()
}

/// What the pacer would ask of a frame at its starting rate.
fn params(keyframe: bool) -> EncodeParams {
    EncodeParams {
        bitrate_bps: 4_000_000,
        frame_interval: Duration::from_millis(33),
        quality: 60,
        keyframe,
        refine: false,
    }
}

/// The test pattern's colour grid at `width` by `height`.
fn grid(width: u32, height: u32) -> Frame {
    Frame::packed(width, height, draw_grid(Size::new(width, height))).expect("grid")
}

/// Decodes `encoded`, which must give a picture.
fn decode(decoder: &mut dyn VideoDecoder, encoded: &Encoded) -> Frame {
    decoder
        .decode(&Packet {
            payload: &encoded.payload,
            width: encoded.width,
            height: encoded.height,
            keyframe: encoded.keyframe,
            timestamp: Duration::ZERO,
        })
        .expect("decodes")
        .expect("a picture")
}

/// The grid comes back recognisable at every size, an odd one included
/// (padded to even sides by the encoder, cropped back by the decoder), and a
/// change of size restarts the stream with a keyframe that the same decoder
/// follows.
#[test]
fn the_grid_survives_h264_at_any_size_and_after_a_resize() {
    for (encoders, decoders) in codecs() {
        bounded(move || {
            let mut encoder = encoders.encoder().expect("an encoder");
            let mut decoder = decoders.decoder().expect("a decoder");
            for (width, height) in [(640, 400), (321, 199), (800, 600)] {
                let frame = grid(width, height);
                let first = encoder
                    .encode(&frame, &params(false))
                    .expect("encodes")
                    .expect("a frame");
                assert!(first.keyframe, "a new size starts with a keyframe");
                assert_eq!((first.width, first.height), (width, height));
                let next = encoder
                    .encode(&frame, &params(false))
                    .expect("encodes")
                    .expect("a frame");
                for encoded in [first, next] {
                    let picture = decode(&mut *decoder, &encoded);
                    assert_eq!((picture.width(), picture.height()), (width, height));
                    assert!(
                        shows_grid(&picture),
                        "{width}x{height} from {:?}",
                        encoders.offer()
                    );
                }
            }
        });
    }
}

/// A keyframe asked for in mid-stream decodes on a decoder that saw nothing
/// before it, which is how a viewer recovers and how one joins.
#[test]
fn a_requested_keyframe_decodes_on_its_own() {
    for (encoders, decoders) in codecs() {
        bounded(move || {
            let mut encoder = encoders.encoder().expect("an encoder");
            let frame = grid(480, 270);
            for _ in 0..3 {
                encoder.encode(&frame, &params(false)).expect("encodes");
            }
            let key = encoder
                .encode(&frame, &params(true))
                .expect("encodes")
                .expect("a keyframe is never skipped");
            assert!(key.keyframe);
            let mut fresh = decoders.decoder().expect("a decoder");
            assert!(shows_grid(&decode(&mut *fresh, &key)));
        });
    }
}

/// Every encoder starts and gives a keyframe of the grid. Where OpenH264 is
/// too old to decode (Ubuntu 24.04's 2.4), this is the encoders' only test.
#[test]
fn every_encoder_gives_a_keyframe() {
    let found = h264();
    if found.encoders.is_empty() {
        skip("encode", &found.encode);
    }
    for encoders in found.encoders {
        bounded(move || {
            let mut encoder = encoders.encoder().expect("an encoder");
            let key = encoder
                .encode(&grid(320, 180), &params(true))
                .expect("encodes")
                .expect("a keyframe is never skipped");
            assert!(
                key.keyframe && !key.payload.is_empty(),
                "{:?}",
                encoders.offer()
            );
            assert_eq!((key.width, key.height), (320, 180));
        });
    }
}

/// Large and portrait windows through every encoder of this machine and its
/// decoder: each size an encoder takes (`fits`) is encoded, two frames, and
/// decoded on a decoder of its own, which must give the grid at that size.
/// Prints, per encoder and size, whether it fits, encodes and decodes, and
/// how long. A Windows viewer's decoder is documented up to 4096x2304, and
/// a hardware encoder takes taller windows than that.
#[test]
#[ignore = "needs a GPU with an H.264 encoder; encodes 4K pictures"]
fn large_and_portrait_windows_decode() {
    let sizes = [(3840, 2160), (2160, 3840), (2304, 4096), (3000, 3000)];
    let found = h264();
    let Some(decoders) = found.decoders.first().cloned() else {
        skip("decode", &found.decode);
        return;
    };
    eprintln!("decoding with {:?}", decoders.offer());
    for encoders in found.encoders {
        let decoders = decoders.clone();
        bounded(move || {
            let offer = encoders.offer();
            let mut failures = Vec::new();
            for (width, height) in sizes {
                if !encoders.fits(width, height) {
                    eprintln!("{offer:?} {width}x{height}: does not fit this encoder");
                    continue;
                }
                let frame = grid(width, height);
                let started = std::time::Instant::now();
                let mut encoder = encoders.encoder().expect("an encoder");
                let encoded: Vec<_> = (0..2)
                    .filter_map(|n| match encoder.encode(&frame, &params(n == 0)) {
                        Ok(encoded) => encoded,
                        Err(error) => {
                            failures.push(format!("{width}x{height}: encode: {error}"));
                            None
                        }
                    })
                    .collect();
                let encode_ms = started.elapsed().as_millis();
                let started = std::time::Instant::now();
                let mut decoder = decoders.decoder().expect("a decoder");
                for unit in &encoded {
                    let result = decoder.decode(&Packet {
                        payload: &unit.payload,
                        width: unit.width,
                        height: unit.height,
                        keyframe: unit.keyframe,
                        timestamp: Duration::ZERO,
                    });
                    let outcome = match result {
                        Ok(Some(picture))
                            if (picture.width(), picture.height()) == (width, height)
                                && shows_grid(&picture) =>
                        {
                            "the grid".to_owned()
                        }
                        Ok(Some(picture)) => {
                            let wrong = format!(
                                "a wrong picture, {}x{}",
                                picture.width(),
                                picture.height()
                            );
                            failures.push(format!("{width}x{height}: {wrong}"));
                            wrong
                        }
                        Ok(None) => {
                            failures.push(format!("{width}x{height}: no picture"));
                            "no picture".to_owned()
                        }
                        Err(error) => {
                            failures.push(format!("{width}x{height}: decode: {error}"));
                            format!("error {error}")
                        }
                    };
                    eprintln!(
                        "{offer:?} {width}x{height}: {} bytes, keyframe {}, decoded: {outcome}",
                        unit.payload.len(),
                        unit.keyframe
                    );
                }
                eprintln!(
                    "{offer:?} {width}x{height}: encode {encode_ms} ms, decode {} ms",
                    started.elapsed().as_millis()
                );
            }
            assert!(failures.is_empty(), "{offer:?}: {failures:#?}");
        });
    }
}

/// The committed stream (`examples/h264_fixture.rs` wrote it from the test
/// pattern with Microsoft's encoder; written again on another OS, its bytes
/// differ) decodes to the grid with every decoder of this machine. It is the
/// macOS decoder's only test of pictures, since nothing on a Mac encodes
/// H.264 yet, and it shows every decoder reads another encoder's stream.
#[test]
fn the_committed_stream_decodes_to_the_grid() {
    let found = h264();
    if found.decoders.is_empty() {
        skip("decode", &found.decode);
    }
    for decoders in found.decoders {
        bounded(move || {
            let mut decoder = decoders.decoder().expect("a decoder");
            let units = fixture();
            for (index, unit) in units.iter().enumerate() {
                let picture = decoder
                    .decode(&packet(unit, index == 0))
                    .expect("decodes")
                    .expect("a picture");
                assert!(
                    shows_grid(&picture),
                    "picture {index} from {:?}",
                    decoders.offer()
                );
            }
            assert_eq!(units.len(), 3);
        });
    }
}

/// Every frame of the committed stream comes out of the call that decodes
/// it, on fresh decoders over and over: a decoder that hands a picture back
/// only with a later input (worker threads not done yet, a decoder that
/// holds frames back) shows every picture a frame late. Bounded in time, so
/// a slow machine runs fewer rounds.
#[test]
fn every_frame_comes_out_of_its_own_decode_call() {
    let found = h264();
    if found.decoders.is_empty() {
        skip("decode", &found.decode);
    }
    for decoders in found.decoders {
        bounded(move || {
            let units = fixture();
            let start = std::time::Instant::now();
            let mut rounds = 0;
            while rounds < 300 && (rounds < 20 || start.elapsed() < Duration::from_secs(20)) {
                let mut decoder = decoders.decoder().expect("a decoder");
                for (index, unit) in units.iter().enumerate() {
                    let picture = decoder.decode(&packet(unit, index == 0));
                    match picture {
                        Ok(Some(_)) => {}
                        other => panic!(
                            "round {rounds}, frame {index} from {:?}: {other:?}",
                            decoders.offer()
                        ),
                    }
                }
                rounds += 1;
            }
        });
    }
}

/// A packet of the fixture's size.
fn packet(payload: &[u8], keyframe: bool) -> Packet<'_> {
    Packet {
        payload,
        width: 160,
        height: 90,
        keyframe,
        timestamp: Duration::ZERO,
    }
}

/// The NAL units of an Annex B access unit, without their start codes.
fn nal_units(access_unit: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= access_unit.len() {
        if access_unit[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let end = starts
                .get(n + 1)
                .map_or(access_unit.len(), |&next| next - 3);
            // A four-byte start code leaves a zero before the next one.
            let end = if end > start && access_unit[end - 1] == 0 && n + 1 < starts.len() {
                end - 1
            } else {
                end
            };
            &access_unit[start..end]
        })
        .collect()
}

/// Writes bits of an H.264 RBSP, with the emulation prevention bytes the
/// format needs.
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    current: u8,
    used: u8,
}

impl Bits {
    /// Appends the low `count` bits of `value`, most significant first.
    fn put(&mut self, value: u32, count: u8) {
        for bit in (0..count).rev() {
            self.current = self.current << 1 | ((value >> bit) & 1) as u8;
            self.used += 1;
            if self.used == 8 {
                let zeros = self.bytes.ends_with(&[0, 0]);
                if zeros && self.current <= 3 {
                    self.bytes.push(3);
                }
                self.bytes.push(self.current);
                (self.current, self.used) = (0, 0);
            }
        }
    }

    /// Appends `value` as unsigned Exp-Golomb.
    fn ue(&mut self, value: u32) {
        let coded = value + 1;
        let length = 32 - coded.leading_zeros() as u8;
        self.put(0, length - 1);
        self.put(coded, length);
    }

    /// The bytes, ended with the RBSP stop bit.
    fn finish(mut self) -> Vec<u8> {
        self.put(1, 1);
        while self.used != 0 {
            self.put(0, 1);
        }
        self.bytes
    }
}

/// A Baseline sequence parameter set for a picture of 16384x16384, twice
/// the largest side devlanes takes.
fn huge_sps() -> Vec<u8> {
    let mut bits = Bits::default();
    bits.put(0x67, 8); // NAL header: SPS.
    bits.put(66, 8); // Baseline.
    bits.put(0, 8); // Constraint flags.
    bits.put(52, 8); // Level 5.2.
    bits.ue(0); // seq_parameter_set_id
    bits.ue(0); // log2_max_frame_num_minus4
    bits.ue(2); // pic_order_cnt_type
    bits.ue(1); // max_num_ref_frames
    bits.put(0, 1); // gaps_in_frame_num_value_allowed_flag
    bits.ue(1023); // pic_width_in_mbs_minus1
    bits.ue(1023); // pic_height_in_map_units_minus1
    bits.put(1, 1); // frame_mbs_only_flag
    bits.put(1, 1); // direct_8x8_inference_flag
    bits.put(0, 1); // frame_cropping_flag
    bits.put(0, 1); // vui_parameters_present_flag
    bits.finish()
}

/// Bytes from a xorshift generator, the same on every run.
fn garbage(length: usize, mut seed: u32) -> Vec<u8> {
    (0..length)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        })
        .collect()
}

/// Feeds `payload` to `decoder`: an error is fine, a panic or a hang is not,
/// and a picture must have the packet's size.
fn feed(decoder: &mut dyn VideoDecoder, payload: &[u8], what: &str) {
    if let Ok(Some(picture)) = decoder.decode(&packet(payload, true)) {
        assert_eq!((picture.width(), picture.height()), (160, 90), "{what}");
    }
}

/// Every decoder survives what a broken or hostile host could send, seeded
/// from the committed stream: garbage with and without start codes, the
/// stream cut short every few bytes, a predicted frame before any parameter
/// set, a parameter set for a picture past devlanes' limit and an empty
/// payload. Afterwards a fresh decoder still decodes the stream.
#[test]
fn every_decoder_survives_broken_input() {
    let found = h264();
    if found.decoders.is_empty() {
        skip("decode", &found.decode);
    }
    for decoders in found.decoders {
        bounded(move || {
            let units = fixture();
            let offer = decoders.offer();
            let fresh = || decoders.decoder().expect("a decoder");
            // The viewer keeps its decoder after input that gave no picture,
            // so the same decoder must decode the next good keyframe.
            let recovers = |decoder: &mut dyn VideoDecoder, after: &str| {
                for (index, unit) in units.iter().enumerate() {
                    let picture = decoder.decode(&packet(unit, index == 0));
                    let picture = picture
                        .unwrap_or_else(|e| panic!("{offer:?} after {after}: {e}"))
                        .unwrap_or_else(|| panic!("{offer:?} after {after}: no picture"));
                    assert!(shows_grid(&picture), "{offer:?} after {after}");
                }
            };

            let mut decoder = fresh();
            for (n, length) in [1, 3, 17, 300, 4096].into_iter().enumerate() {
                let noise = garbage(length, 0x9e37_79b9 ^ n as u32);
                feed(&mut *decoder, &noise, "garbage");
                let mut coded = vec![0, 0, 0, 1];
                coded.extend_from_slice(&noise);
                feed(&mut *decoder, &coded, "garbage after a start code");
            }
            recovers(&mut *decoder, "garbage");

            let mut decoder = fresh();
            for cut in (0..units[0].len()).step_by(5) {
                feed(&mut *decoder, &units[0][..cut], "a cut keyframe");
            }
            recovers(&mut *decoder, "cut keyframes");

            let mut decoder = fresh();
            feed(&mut *decoder, units[1], "a predicted frame first");
            recovers(&mut *decoder, "a predicted frame first");

            let nals = nal_units(units[0]);
            let mut huge = Vec::new();
            for unit in nals {
                huge.extend_from_slice(&[0, 0, 0, 1]);
                match unit[0] & 0x1f {
                    7 => huge.extend_from_slice(&huge_sps()),
                    _ => huge.extend_from_slice(unit),
                }
            }
            // Every wrapper sees the size before it copies a picture out, and
            // refuses it as a payload that is not the announced picture;
            // a decoder may also refuse the parameter set itself.
            let mut decoder = fresh();
            let result = decoder.decode(&packet(&huge, true));
            eprintln!("{offer:?}: a 16384x16384 parameter set gives {result:?}");
            assert!(
                matches!(
                    result,
                    Err(CodecError::BadPayload { .. } | CodecError::Backend { .. }) | Ok(None)
                ),
                "{offer:?} took a 16384x16384 parameter set: {result:?}"
            );

            let mut decoder = fresh();
            assert!(
                matches!(
                    decoder.decode(&packet(&[], true)),
                    Err(CodecError::BadPayload { .. })
                ),
                "an empty payload from {offer:?}"
            );
        });
    }
}

/// Rows of fine coloured strokes on white, like small text, which 4:2:0 at a
/// low bitrate blurs.
fn text(width: u32, height: u32) -> Frame {
    let mut pixels = vec![0xffu8; width as usize * height as usize * 4];
    let mut seed = 0x2545_f491_u32;
    for y in 0..height {
        for x in 0..width {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // Glyph-sized cells with a line of space between rows of text.
            if y % 14 < 11 && x % 8 < 6 && seed.is_multiple_of(3) {
                let at = (y as usize * width as usize + x as usize) * 4;
                let colour = match (x / 64 + y / 14) % 3 {
                    0 => [0x20, 0x20, 0x20],
                    1 => [0xc0, 0x30, 0x20],
                    _ => [0x20, 0x60, 0xd0],
                };
                pixels[at..at + 3].copy_from_slice(&colour);
            }
        }
    }
    Frame::packed(width, height, pixels).expect("text")
}

/// The mean difference in brightness between two pictures of one size. The
/// colour of single pixels is lost to 4:2:0 at any quality, so edges, which
/// make text readable, are what a refinement can bring back.
fn distance(a: &Frame, b: &Frame) -> f64 {
    let (a, b) = (a.to_packed(), b.to_packed());
    let luma = |px: &[u8; 4]| {
        0.0722 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.2126 * f64::from(px[2])
    };
    let total: f64 = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .map(|(x, y)| (luma(x) - luma(y)).abs())
        .sum();
    total / (a.len() / 4) as f64
}

/// How a decoded picture differs from the exact one: the mean difference
/// per channel, the mean of brightness alone (which 4:2:0 keeps at full
/// resolution), the pixels with a channel off by more than 40, and how many
/// of those lie in a 2x2 block of one colour difference in the exact
/// picture. 4:2:0 keeps one colour difference per 2x2 block, so a block
/// across a colour edge cannot come back exact at any quality; a far pixel
/// in a block of one colour difference (white on black, say) is a loss of
/// brightness the refinement should have taken away.
#[derive(Debug, Clone, Copy)]
struct Error {
    channel: f64,
    luma: f64,
    far: usize,
    far_in_flat_blocks: usize,
}

/// The BT.709 colour difference (Cb, Cr) of a BGRA pixel, which 4:2:0
/// keeps once per 2x2 block; white, grey and black have none.
fn chroma(pixel: &[u8; 4]) -> (f64, f64) {
    let [b, g, r] = [pixel[0], pixel[1], pixel[2]].map(f64::from);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    ((b - y) / 1.8556, (r - y) / 1.5748)
}

/// [`Error`] of `decoded` against `exact`.
fn error(decoded: &Frame, exact: &Frame) -> Error {
    let (a, b) = (decoded.to_packed(), exact.to_packed());
    let width = exact.width() as usize;
    let (a, b) = (a.as_chunks::<4>().0, b.as_chunks::<4>().0);
    let mut channel = 0.0;
    let mut far = 0;
    let mut far_in_flat_blocks = 0;
    for (index, (x, y)) in a.iter().zip(b).enumerate() {
        let diffs = [0, 1, 2].map(|c| x[c].abs_diff(y[c]));
        channel += diffs.iter().map(|d| f64::from(*d)).sum::<f64>() / 3.0;
        if diffs.iter().any(|d| *d > 40) {
            far += 1;
            let (column, row) = ((index % width) & !1, (index / width) & !1);
            let block = [(0, 0), (1, 0), (0, 1), (1, 1)]
                .map(|(dx, dy)| b.get((row + dy) * width + column + dx).map(chroma));
            let flat = block.iter().all(|c| match (c, block[0]) {
                (Some(c), Some(first)) => {
                    (c.0 - first.0).abs() < 4.0 && (c.1 - first.1).abs() < 4.0
                }
                _ => true,
            });
            far_in_flat_blocks += usize::from(flat);
        }
    }
    Error {
        channel: channel / a.len() as f64,
        luma: distance(decoded, exact),
        far,
        far_in_flat_blocks,
    }
}

/// End to end through a GUI host, as a viewer sees it: a test-pattern host
/// streaming in this machine's H.264 to a client that decodes and
/// acknowledges like a viewer, on loopback. Once the picture has been still
/// for a second (at the start, and after a click drew the press marker),
/// the pacer's refinement has made the decoded picture closer to the exact
/// `raw` screenshot than the frame that first showed it. What the
/// refinement cannot take away is 4:2:0's colour at half resolution: every
/// pixel still far off lies in a 2x2 block across a colour edge.
#[test]
fn a_still_window_is_refined_end_to_end() {
    let found = h264();
    if found.encoders.is_empty() {
        return skip("encode", &found.encode);
    }
    if found.decoders.is_empty() {
        return skip("decode", &found.decode);
    }
    bounded(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(refined_end_to_end(found.encoders, found.decoders));
    });
}

/// The frames `events` decodes in `still` without input: their sequence
/// number, whether each was a keyframe, and its error against `exact`.
async fn watch(
    events: &mut devlanes_gui_client::Events,
    exact: Frame,
    still: Duration,
) -> Vec<(u64, bool, Error)> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + still;
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.next()).await {
        if let devlanes_gui_client::Event::Frame(decoded) = event {
            seen.push((decoded.seq, decoded.keyframe, error(&decoded.frame, &exact)));
        }
    }
    seen
}

/// How long the end-to-end test watches a still picture.
const STILL: Duration = Duration::from_secs(4);

/// The body of [`a_still_window_is_refined_end_to_end`].
async fn refined_end_to_end(
    encoders: Vec<Arc<dyn EncoderBackend>>,
    decoders: Vec<Arc<dyn DecoderBackend>>,
) {
    use devlanes_gui_client::{ClientOptions, connect};
    use devlanes_gui_host::{ServeOptions, TestPattern, TestPatternOptions, serve, start_backend};
    use devlanes_gui_proto::{Buttons, Point, Role};

    let (backend, _handle) = TestPattern::new(TestPatternOptions::default());
    let running = start_backend(backend).await.expect("the pattern starts");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let mut options = ServeOptions::new("acme:desktop");
    options.encoders = encoders;
    let shutdown = options.shutdown.clone();
    let served = tokio::spawn(serve(listener, running, options));
    let viewer = ClientOptions::new(Role::Viewer, "test:1", "test").with_decoders(decoders);
    let (client, mut events) = connect(address, viewer).await.expect("a viewer");
    let window = client.welcome().windows[0].id;

    let exact = client
        .screenshot(Some(window))
        .await
        .expect("the exact picture")
        .frame;
    // Long enough for the refinements (the first 400 ms after the picture
    // settled, a finer one 400 ms after that) on a loaded runner.
    let first = watch(&mut events, exact, STILL).await;

    client
        .click(window, Point::new(100, 60), Buttons::LEFT)
        .expect("a click");
    client.sync().await.expect("the click applied");
    let exact = client
        .screenshot(Some(window))
        .await
        .expect("the exact picture")
        .frame;
    let clicked = watch(&mut events, exact, STILL).await;
    client.close();
    shutdown.cancel();
    let _ = served.await;

    for (what, frames) in [("at the start", &first), ("after a click", &clicked)] {
        let (Some(shown), Some(last)) = (frames.first(), frames.last()) else {
            panic!("no frame {what}");
        };
        assert!(frames.len() >= 2, "no refinement {what}: {frames:?}");
        let measured = format!(
            "mean difference per channel {:.2} to {:.2}, luma {:.2} to {:.2}, {} of the {} pixels far off in blocks of one colour (worst frame {})",
            shown.2.channel,
            last.2.channel,
            shown.2.luma,
            last.2.luma,
            last.2.far_in_flat_blocks,
            last.2.far,
            frames
                .iter()
                .map(|(_, _, e)| e.far_in_flat_blocks)
                .max()
                .unwrap_or(0)
        );
        assert!(
            last.2.luma < shown.2.luma && last.2.channel < shown.2.channel,
            "the refinement did not sharpen the picture {what}: {measured}"
        );
        // What is left is 4:2:0's: every pixel still far off lies in a
        // block across a colour edge.
        assert_eq!(
            last.2.far_in_flat_blocks, 0,
            "loss outside colour edges {what}: {measured}"
        );
    }
}

/// After the picture stops changing, the refinement the pacer asks for on a
/// fast link (quality 100) brings the picture at least 15% closer than the
/// last frame at the low rate, comes as a predicted frame (an IDR would
/// make every viewer start over) and costs at most about 1.5 times the
/// stream's keyframe.
#[test]
fn a_refinement_sharpens_a_still_picture() {
    for (encoders, decoders) in codecs() {
        bounded(move || {
            let mut encoder = encoders.encoder().expect("an encoder");
            let mut decoder = decoders.decoder().expect("a decoder");
            let picture = text(640, 360);
            // What the pacer asks on a slow link.
            let slow = EncodeParams {
                bitrate_bps: 300_000,
                quality: 20,
                ..params(false)
            };
            let (mut last, mut keyframe_bytes) = (None, 0);
            for _ in 0..5 {
                if let Some(encoded) = encoder.encode(&picture, &slow).expect("encodes") {
                    if encoded.keyframe {
                        keyframe_bytes = encoded.payload.len();
                    }
                    last = Some(decode(&mut *decoder, &encoded));
                }
            }
            let before = distance(&picture, &last.expect("a frame at the low rate"));
            let refine = EncodeParams {
                refine: true,
                quality: 100,
                ..slow
            };
            let refined = encoder
                .encode(&picture, &refine)
                .expect("encodes")
                .expect("a refinement");
            let offer = encoders.offer();
            assert!(
                !refined.keyframe,
                "a refinement is no keyframe from {offer:?}"
            );
            let after = distance(&picture, &decode(&mut *decoder, &refined));
            eprintln!(
                "{offer:?}: {before:.2} to {after:.2} in {} bytes after a {keyframe_bytes}-byte keyframe",
                refined.payload.len()
            );
            assert!(
                refined.payload.len() * 2 <= keyframe_bytes * 3,
                "a refinement of {} bytes after a {keyframe_bytes}-byte keyframe from {offer:?}",
                refined.payload.len()
            );
            assert!(
                after <= before * 0.85,
                "refined {after:.2} against {before:.2} from {offer:?}"
            );
        });
    }
}
