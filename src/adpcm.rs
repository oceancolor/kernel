//! IMA ADPCM (4-bit) pure-integer codec for voice uplink compression.
//!
//! Compresses 16 kHz 16-bit mono PCM by 4x (32 KB/s -> 8 KB/s payload, plus a
//! 4-byte frame header per chunk). Pure integer math runs fast on RV32IMC
//! without an FPU.
//!
//! Frame format: [sample0_lo, sample0_hi, initial_index, 0] + packed nibbles
//! (low nibble = even sample, high nibble = odd sample). Sample 0 is sent in
//! full; remaining `len - 1` samples are encoded (an odd count is zero-padded
//! in the last low nibble). Recommended chunk = 161 samples (1 anchor + 160
//! nibbles = 4 + 80 = 84 bytes per 10 ms @16 kHz -> ~8.4 KB/s).

#![allow(dead_code)]

pub const HEADER_LEN: usize = 4;

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45,
    50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307,
    337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899,
    15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const INDEX_TABLE: [i8; 16] = [
    -1, -1, -1, -1, 2, 4, 6, 8,
    -1, -1, -1, -1, 2, 4, 6, 8,
];

fn encode_nibble(sample: i16, predictor: &mut i32, index: &mut i32) -> u8 {
    let step = STEP_TABLE[*index as usize];
    let mut diff = sample as i32 - *predictor;
    let mut sign: u8 = 0;
    if diff < 0 {
        sign = 8;
        diff = -diff;
    }
    let mut delta = 0u8;
    let mut tempstep = step;
    if diff >= tempstep {
        delta |= 4;
        diff -= tempstep;
    }
    tempstep >>= 1;
    if diff >= tempstep {
        delta |= 2;
        diff -= tempstep;
    }
    tempstep >>= 1;
    if diff >= tempstep {
        delta |= 1;
    }

    *predictor = reconstruct(*predictor, delta, step, sign);
    *index = (*index + INDEX_TABLE[(delta | sign) as usize] as i32).clamp(0, 88);
    delta | sign
}

fn reconstruct(predictor: i32, code: u8, step: i32, sign: u8) -> i32 {
    let mut diff = step >> 3;
    if code & 4 != 0 { diff += step; }
    if code & 2 != 0 { diff += step >> 1; }
    if code & 1 != 0 { diff += step >> 2; }
    let next = if sign != 0 { predictor - diff } else { predictor + diff };
    next.clamp(-32768, 32767)
}

fn decode_nibble(code: u8, predictor: &mut i32, index: &mut i32) -> i16 {
    let step = STEP_TABLE[*index as usize];
    let sign = code & 8;
    let delta = code & 7;
    *predictor = reconstruct(*predictor, delta, step, sign);
    *index = (*index + INDEX_TABLE[code as usize] as i32).clamp(0, 88);
    *predictor as i16
}

/// Encode `pcm` into an IMA ADPCM frame, maintaining streaming `index` / `prev`
/// state across frames. Returns encoded byte length.
pub fn encode_frame(
    pcm: &[i16],
    index: &mut u8,
    prev: &mut i16,
    out: &mut [u8],
) -> Option<usize> {
    if pcm.is_empty() || out.len() < HEADER_LEN {
        return None;
    }
    let n = pcm.len();
    let packed = (n - 1 + 1) / 2; // ceil((n-1)/2)
    let total = HEADER_LEN + packed;
    if out.len() < total {
        return None;
    }
    // Anchor sample: emit actual first sample (or `prev` anchor then encode all n).
    let anchor = pcm[0];
    out[0..2].copy_from_slice(&anchor.to_le_bytes());
    out[2] = *index;
    out[3] = 0;
    let mut pred = anchor as i32;
    let mut idx = *index as i32;
    for i in 1..n {
        let code = encode_nibble(pcm[i], &mut pred, &mut idx);
        let byte_i = HEADER_LEN + (i - 1) / 2;
        if (i - 1) % 2 == 0 {
            out[byte_i] = code & 0x0f;
        } else {
            out[byte_i] |= (code & 0x0f) << 4;
        }
    }
    *index = idx.clamp(0, 88) as u8;
    *prev = pred as i16;
    Some(total)
}

/// Decode an IMA ADPCM frame into `out` PCM samples. Returns sample count.
pub fn decode_frame(
    frame: &[u8],
    index: &mut u8,
    prev: &mut i16,
    out: &mut [i16],
) -> Option<usize> {
    if frame.len() < HEADER_LEN || out.is_empty() {
        return None;
    }
    let anchor = i16::from_le_bytes([frame[0], frame[1]]);
    let mut idx = (frame[2] as usize).min(88) as i32;
    let mut pred = anchor as i32;
    out[0] = anchor;

    let packed = frame.len() - HEADER_LEN;
    let mut o = 1usize;
    for b in 0..packed {
        let byte = frame[HEADER_LEN + b];
        let lo = byte & 0x0f;
        if o < out.len() {
            out[o] = decode_nibble(lo, &mut pred, &mut idx);
            o += 1;
        }
        let hi = (byte >> 4) & 0x0f;
        if o < out.len() {
            out[o] = decode_nibble(hi, &mut pred, &mut idx);
            o += 1;
        }
    }
    *index = idx as u8;
    *prev = pred as i16;
    Some(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_ratio_and_waveform_fidelity() {
        // Synthesize 1 second (16000 samples) of 440 Hz tone at moderate amplitude (integer math).
        let mut pcm = [0i16; 1600];
        // Fixed-point sine approximation via phase accumulator
        let mut phase: i32 = 0;
        let step = (440 * 65536) / 16000; // phase in 1/65536 cycles
        for s in pcm.iter_mut() {
            phase = (phase + step) & 0xffff;
            // simple triangle-ish wave with harmonic shaping -> smooth ramp wave
            let tri = if phase < 32768 { (phase * 2 - 32768) / 3 } else { ((65536 - phase) * 2 - 32768) / 3 };
            *s = tri.clamp(-8000, 8000) as i16;
        }

        let mut tx_index = 0u8;
        let mut tx_prev = 0i16;
        let mut rx_index = 0u8;
        let mut rx_prev = 0i16;
        let mut enc_buf = [0u8; 2048];
        let mut dec_pcm = [0i16; 1600];

        // Split into 10ms-like chunks of 161 samples
        let mut pos = 0;
        while pos + 161 <= pcm.len() {
            let en = encode_frame(&pcm[pos..pos + 161], &mut tx_index, &mut tx_prev, &mut enc_buf).unwrap();
            // Expected size: 4 + 80 = 84 bytes for 161 samples
            assert_eq!(en, 84);
            assert!((84 * 1600 / 161) < 850); // ~0.84 bytes/sample => ~13.5 KB/s for raw, or 8.4KB/s at 100 frames/s
            let dn = decode_frame(&enc_buf[..en], &mut rx_index, &mut rx_prev, &mut dec_pcm[pos..]).unwrap();
            assert_eq!(dn, 161);
            pos += 161;
        }
        assert_eq!(tx_index, rx_index); // encoder/decoder states stay in sync
        assert_eq!(tx_prev, rx_prev);

        // Correlation / amplitude tracking check: last decoded samples should resemble original within tolerance
        let mut err_sum: i64 = 0;
        let mut orig_sum: i64 = 0;
        for i in 0..dec_pcm.len().min(pos) {
            let d = (pcm[i] as i64) - (dec_pcm[i] as i64);
            err_sum += d.abs();
            orig_sum += (pcm[i] as i64).abs();
        }
        assert!(orig_sum > 0);
        // Mean absolute error should be small relative to signal amplitude (<12%)
        assert!(err_sum * 100 < orig_sum * 12, "MAE ratio too high: {} vs {}", err_sum, orig_sum);
    }

    #[test]
    fn rejects_short_buffers() {
        let mut out = [0u8; 64];
        assert!(encode_frame(&[], &mut 0u8, &mut 0i16, &mut out).is_none());
        assert!(encode_frame(&[1, 2, 3], &mut 0u8, &mut 0i16, &mut out[..4]).is_none());
    }
}
