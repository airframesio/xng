//! Shared front end vs per-carrier DDCs: two STD-C carriers in one wideband
//! capture must decode through [`StdcMultiChannelDecoder`] exactly as they
//! do through one [`StdcChannelDecoder`] each.

use num_complex::Complex;
use xng_dsp::FastConvPlan;
use xng_mode_stdc::frame::encode_frame;
use xng_mode_stdc::modulate::modulate;
use xng_mode_stdc::multi::StdcMultiChannelDecoder;
use xng_mode_stdc::packet::build_packet;
use xng_mode_stdc::StdcChannelDecoder;

fn egc_packet(text: &[u8]) -> Vec<u8> {
    let mut body = vec![0xB0, 0u8, 0x31, (1 << 5) | 1];
    body.extend(881u16.to_be_bytes());
    body.push(1);
    body.push(0);
    body.extend([0x12, 0x34, 0x56, 0x78]);
    body.extend(text);
    body[1] = body.len() as u8;
    build_packet(&body)
}

fn frame(text: &[u8], frame_number: u16) -> Vec<u8> {
    let mut payload = Vec::new();
    let [hi, lo] = frame_number.to_be_bytes();
    payload.extend(build_packet(&[0x7D, 1, hi, lo, 0, 0, 1, 0x10, 0, 0, 0, 0]));
    payload.extend(egc_packet(text));
    payload.resize(639, 0);
    encode_frame(&payload)
}

const FS: f64 = 2_400_000.0;
/// A 5 kHz-raster LES carrier and an off-raster one, both off bin centre.
const CARRIERS: [(f64, &[u8], u16); 2] =
    [(-602_500.0 - 110.0, b"NAVAREA IV 0001", 1000), (387_510.0 + 75.0, b"MET WARNING 0002", 2000)];

fn capture(fs: f64, carriers: &[(f64, &[u8], u16)]) -> Vec<Complex<f32>> {
    let mut wide: Vec<Complex<f32>> = Vec::new();
    for &(off, text, fno) in carriers {
        let syms = frame(text, fno);
        let mut all: Vec<u8> = (0..4000).map(|i| (i % 2) as u8).collect();
        all.extend(&syms);
        all.extend(&syms);
        let iq = modulate(&all, 1200.0, fs, off, 0.3);
        if wide.len() < iq.len() {
            wide.resize(iq.len(), Complex::new(0.0, 0.0));
        }
        for (w, s) in wide.iter_mut().zip(iq) {
            *w += s;
        }
    }
    wide
}

#[test]
fn shared_front_end_decodes_every_carrier() {
    let (fs, carriers) = (FS, CARRIERS);
    let wide = capture(fs, &carriers);
    let offs: Vec<f64> = carriers.iter().map(|c| c.0).collect();
    let mut shared = StdcMultiChannelDecoder::new(fs, &offs).unwrap();
    let mut single: Vec<_> = offs.iter().map(|&o| StdcChannelDecoder::new(fs, o).unwrap()).collect();
    let mut a: Vec<Vec<_>> = vec![Vec::new(); 2];
    let mut b: Vec<Vec<_>> = vec![Vec::new(); 2];
    for blk in wide.chunks(65_536) {
        for (k, p) in shared.process(blk).into_iter().enumerate() {
            a[k].extend(p);
        }
        for (k, d) in single.iter_mut().enumerate() {
            b[k].extend(d.process(blk));
        }
    }
    for (k, &(_, text, fno)) in carriers.iter().enumerate() {
        let want = std::str::from_utf8(text).unwrap();
        for (path, got) in [("shared", &a[k]), ("per-carrier", &b[k])] {
            let egc = got.iter().filter(|p| p.name == "egc-message").collect::<Vec<_>>();
            assert!(!egc.is_empty(), "{path} carrier {k}: no EGC");
            assert!(egc.iter().all(|p| p.text.as_deref() == Some(want)), "{path} carrier {k}: wrong text");
            let bb = got.iter().find(|p| p.name == "bulletin-board").expect("BB");
            assert_eq!(bb.details["frame_number"], fno, "{path} carrier {k}: crosstalk");
        }
        assert!(a[k].len() >= b[k].len(), "carrier {k}: shared {} < per-carrier {}", a[k].len(), b[k].len());
    }
}

/// Overlap-save blocks of `x` as a shared capture cuts them: block `i` is
/// the input from `i·H − V`, the stream starting with `V` zeros of history
/// and padded with zeros past its end.
fn blocks(p: &FastConvPlan, x: &[Complex<f32>]) -> Vec<Vec<Complex<f32>>> {
    let h = p.hop();
    let mut s = vec![Complex::new(0.0, 0.0); p.v];
    s.extend_from_slice(x);
    s.resize(s.len() + 2 * p.n, Complex::new(0.0, 0.0));
    (0..).map(|i| i * h).take_while(|&o| o + p.n <= s.len()).map(|o| s[o..o + p.n].to_vec()).collect()
}

/// On a radio shared with other sessions, the decoder reads the block
/// transform computed once for all of them: it must decode exactly what it
/// decodes fed the samples on the same geometry.
#[test]
fn a_shared_block_transform_decodes_what_the_samples_do() {
    // A second of quiet after the last frame, as a live carrier would go
    // on: both paths then see every frame end, whatever each pads at the
    // end of the stream.
    let mut wide = capture(FS, &CARRIERS);
    wide.resize(wide.len() + FS as usize, Complex::new(0.0, 0.0));
    let offs: Vec<f64> = CARRIERS.iter().map(|c| c.0).collect();
    let plan = FastConvPlan::for_channels(FS, &[StdcMultiChannelDecoder::FASTCONV_USE], &offs).unwrap();
    let names = |v: &[Vec<xng_mode_stdc::packet::StdcPacket>]| -> Vec<Vec<(String, Option<String>)>> {
        v.iter().map(|ps| ps.iter().map(|p| (p.name.to_string(), p.text.clone())).collect()).collect()
    };

    let mut own = StdcMultiChannelDecoder::new_on_plan(plan.clone(), &offs).unwrap();
    let mut want = vec![Vec::new(), Vec::new()];
    for blk in wide.chunks(65_536) {
        for (k, p) in own.process(blk).into_iter().enumerate() {
            want[k].extend(p);
        }
    }
    for (k, p) in own.finish().into_iter().enumerate() {
        want[k].extend(p);
    }

    let mut fed = StdcMultiChannelDecoder::new_on_plan(plan.clone(), &offs).unwrap();
    let mut got = vec![Vec::new(), Vec::new()];
    for (i, b) in blocks(&plan, &wide).iter().enumerate() {
        let bins = fed.fastconv().unwrap().transform(b);
        for (k, p) in fed.process_spectrum(i as u64, &bins).unwrap().into_iter().enumerate() {
            got[k].extend(p);
        }
    }
    assert!(fed.finish().iter().all(Vec::is_empty), "a front end fed spectra holds nothing back");
    assert!(want.iter().all(|w| w.iter().any(|p| p.name == "egc-message")), "every carrier decodes");
    assert_eq!(names(&got), names(&want));
}
