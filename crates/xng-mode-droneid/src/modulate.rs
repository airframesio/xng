//! Specification-faithful DroneID burst modulator, for loopback tests and
//! synthetic fixtures. It only ever produces sample buffers; nothing in
//! xng transmits.

use crate::gold::{gold_sequence, DRONEID_C_INIT};
use crate::ofdm::*;
use crate::turbo::{encode_block, BLOCK_BYTES, E};
use rustfft::FftPlanner;

/// Modulate one burst at 15.36 MS/s carrying `frame` (length byte, record,
/// CRC-16), zero-padded to the transport block. `nine_symbols` selects the
/// full burst; `false` leaves out the first symbol as older drones do.
/// Mean power over the burst is about 1.
pub fn modulate_burst(frame: &[u8], nine_symbols: bool) -> Vec<C32> {
    assert!(frame.len() <= BLOCK_BYTES - 3);
    let mut payload = frame.to_vec();
    payload.resize(BLOCK_BYTES - 3, 0);
    let coded = encode_block(&payload);
    let scr = gold_sequence(DRONEID_C_INIT, E);
    let bits: Vec<u8> = coded.iter().zip(&scr).map(|(a, b)| a ^ b).collect();

    let per_symbol = 2 * CARRIERS;
    let mut carriers: Vec<Vec<C32>> = Vec::with_capacity(SYMBOLS);
    let mut data = 0;
    for s in 0..SYMBOLS {
        let c = if s == ZC1_SYMBOL {
            zc_carriers(ZC1_ROOT)
        } else if s == ZC2_SYMBOL {
            zc_carriers(ZC2_ROOT)
        } else if s == 0 {
            // The first symbol is the scrambler run over zeros.
            scr[..per_symbol]
                .chunks(2)
                .map(|p| qpsk(p[0], p[1]))
                .collect()
        } else {
            let b = &bits[data * per_symbol..(data + 1) * per_symbol];
            data += 1;
            b.chunks(2).map(|p| qpsk(p[0], p[1])).collect()
        };
        carriers.push(c);
    }

    let ifft = FftPlanner::<f32>::new().plan_fft_inverse(FFT_SIZE);
    let scale = 1.0 / (CARRIERS as f32).sqrt();
    let mut out = Vec::new();
    for (s, c) in carriers.iter().enumerate() {
        if s == 0 && !nine_symbols {
            continue;
        }
        let mut buf = vec![C32::new(0.0, 0.0); FFT_SIZE];
        for (i, v) in c.iter().enumerate() {
            buf[carrier_bin(i, 0)] = *v;
        }
        ifft.process(&mut buf);
        for v in buf.iter_mut() {
            *v *= scale;
        }
        let first = if nine_symbols { 0 } else { 1 };
        let cp = if s == first || s == SYMBOLS - 1 {
            CP_LONG
        } else {
            CP_SHORT
        };
        out.extend_from_slice(&buf[FFT_SIZE - cp..]);
        out.extend_from_slice(&buf);
    }
    out
}
