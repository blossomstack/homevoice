//! Beamforming over the speaker's four mics: MVDR, which keeps sound from the talker's
//! direction and turns down whatever the noise covariance says the noise is (a TV in a
//! fixed spot, the speaker's own output).
//!
//! The talker's direction is never assumed: it is the generalized eigenvector of the
//! noisy and noise-only covariances, so it needs no mic geometry.

use std::ops::Range;

use rustfft::FftPlanner;
use rustfft::num_complex::Complex;

type C = Complex<f64>;

const N: usize = 512; // 32 ms at 16 kHz
const HOP: usize = N / 2;
const BINS: usize = N / 2 + 1;
/// Diagonal loading relative to the mean mic power: keeps the four closely spaced mics
/// from being "superdirective" at low frequencies, which boosts their self-noise.
const LOADING: f64 = 1e-2;

/// Beamforms `mics` (equal lengths, 16 kHz). `noise` is a sample range with only noise
/// in it (nobody talking). Falls back to the plain mix when there's too little audio.
pub fn mvdr(mics: &[Vec<i16>], noise: Range<usize>) -> Vec<i16> {
    let m = mics.len();
    let len = mics.first().map_or(0, Vec::len);
    if m < 2 || len < N * 4 {
        return mix(mics);
    }
    let spectra: Vec<Vec<Vec<C>>> = mics.iter().map(|x| stft(x)).collect(); // [mic][frame][bin]
    let frames = spectra[0].len();
    let power: Vec<f64> = (0..frames).map(|t| (0..m).map(|i| spectra[i][t].iter().map(C::norm_sqr).sum::<f64>()).sum()).collect();
    let noise_frames: Vec<usize> = (0..frames).filter(|&t| t * HOP >= noise.start && t * HOP + N <= noise.end).collect();
    if noise_frames.len() < 4 {
        return mix(mics);
    }
    let noise_power = noise_frames.iter().map(|&t| power[t]).sum::<f64>() / noise_frames.len() as f64;
    let loud: Vec<usize> = (0..frames).filter(|&t| t * HOP >= noise.end && power[t] > 2.0 * noise_power).collect();
    if loud.len() < 4 {
        return mix(mics);
    }

    let mut out_spec = vec![vec![C::default(); BINS]; frames];
    for k in 0..BINS {
        let rn = covariance(&spectra, &noise_frames, k);
        let rx = covariance(&spectra, &loud, k);
        let Some(rn_inv) = invert(&rn) else { continue };
        let steer = steering(&rn, &rn_inv, &rx);
        let rn_inv_d = mat_vec(&rn_inv, &steer);
        let denom: C = steer.iter().zip(&rn_inv_d).map(|(d, r)| d.conj() * r).sum();
        if denom.norm() < 1e-12 {
            continue;
        }
        let w: Vec<C> = rn_inv_d.iter().map(|r| r / denom).collect();
        for (t, out) in out_spec.iter_mut().enumerate() {
            out[k] = (0..m).map(|i| w[i].conj() * spectra[i][t][k]).sum();
        }
    }
    istft(&out_spec, len)
}

/// The four mics averaged.
pub fn mix(mics: &[Vec<i16>]) -> Vec<i16> {
    let len = mics.first().map_or(0, Vec::len);
    (0..len).map(|j| (mics.iter().map(|x| x[j] as i32).sum::<i32>() / mics.len().max(1) as i32) as i16).collect()
}

fn window() -> Vec<f64> {
    (0..N).map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / N as f64).cos()).sqrt()).collect()
}

fn stft(x: &[i16]) -> Vec<Vec<C>> {
    let fft = FftPlanner::new().plan_fft_forward(N);
    let w = window();
    let frames = x.len().saturating_sub(N) / HOP + 1;
    (0..frames)
        .map(|t| {
            let mut buf: Vec<C> = (0..N).map(|i| C::new(x[t * HOP + i] as f64 * w[i], 0.0)).collect();
            fft.process(&mut buf);
            buf.truncate(BINS);
            buf
        })
        .collect()
}

/// Overlap-add with the same sqrt-Hann: at 50% overlap the two windows sum to one.
fn istft(spec: &[Vec<C>], len: usize) -> Vec<i16> {
    let ifft = FftPlanner::new().plan_fft_inverse(N);
    let w = window();
    let mut out = vec![0f64; len.max(spec.len() * HOP + N)];
    for (t, bins) in spec.iter().enumerate() {
        let mut buf = vec![C::default(); N];
        buf[..BINS].copy_from_slice(bins);
        for k in 1..N / 2 {
            buf[N - k] = bins[k].conj();
        }
        ifft.process(&mut buf);
        for i in 0..N {
            out[t * HOP + i] += buf[i].re / N as f64 * w[i];
        }
    }
    out.truncate(len);
    out.iter().map(|v| v.round().clamp(-32768.0, 32767.0) as i16).collect()
}

fn covariance(spectra: &[Vec<Vec<C>>], frames: &[usize], k: usize) -> Vec<Vec<C>> {
    let m = spectra.len();
    let mut r = vec![vec![C::default(); m]; m];
    for &t in frames {
        for i in 0..m {
            for j in 0..m {
                r[i][j] += spectra[i][t][k] * spectra[j][t][k].conj();
            }
        }
    }
    let n = frames.len() as f64;
    let trace = (0..m).map(|i| r[i][i].re).sum::<f64>() / n / m as f64;
    for (i, row) in r.iter_mut().enumerate() {
        for v in row.iter_mut() {
            *v /= n;
        }
        row[i] += C::new(LOADING * trace + 1e-9, 0.0);
    }
    r
}

/// The talker's relative transfer function: the principal eigenvector of Rn⁻¹·Rx, mapped
/// back through Rn and scaled so the first mic is the reference.
fn steering(rn: &[Vec<C>], rn_inv: &[Vec<C>], rx: &[Vec<C>]) -> Vec<C> {
    let m = rn.len();
    let a: Vec<Vec<C>> = (0..m).map(|i| (0..m).map(|j| (0..m).map(|l| rn_inv[i][l] * rx[l][j]).sum()).collect()).collect();
    let mut v = vec![C::new(1.0, 0.0); m];
    for _ in 0..30 {
        v = mat_vec(&a, &v);
        let norm = v.iter().map(C::norm_sqr).sum::<f64>().sqrt();
        if norm < 1e-300 {
            return vec![C::new(1.0, 0.0); m];
        }
        v.iter_mut().for_each(|x| *x /= norm);
    }
    let d = mat_vec(rn, &v);
    let reference = d[0];
    if reference.norm() < 1e-12 {
        return vec![C::new(1.0, 0.0); m];
    }
    d.iter().map(|x| x / reference).collect()
}

fn mat_vec(a: &[Vec<C>], v: &[C]) -> Vec<C> {
    a.iter().map(|row| row.iter().zip(v).map(|(x, y)| x * y).sum()).collect()
}

/// Gauss-Jordan with partial pivoting.
fn invert(a: &[Vec<C>]) -> Option<Vec<Vec<C>>> {
    let m = a.len();
    let mut aug: Vec<Vec<C>> = a
        .iter()
        .enumerate()
        .map(|(i, row)| row.iter().copied().chain((0..m).map(|j| C::new((i == j) as u8 as f64, 0.0))).collect())
        .collect();
    for col in 0..m {
        let pivot = (col..m).max_by(|&x, &y| aug[x][col].norm().total_cmp(&aug[y][col].norm()))?;
        if aug[pivot][col].norm() < 1e-300 {
            return None;
        }
        aug.swap(col, pivot);
        let p = aug[col][col];
        aug[col].iter_mut().for_each(|x| *x /= p);
        for row in 0..m {
            if row != col {
                let f = aug[row][col];
                if f != C::default() {
                    let pivot_row = aug[col].clone();
                    aug[row].iter_mut().zip(&pivot_row).for_each(|(x, y)| *x -= f * y);
                }
            }
        }
    }
    Some(aug.into_iter().map(|row| row[m..].to_vec()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source reaching each mic with a different delay (samples), as from one direction.
    fn arrive(signal: &[f64], delays: &[usize], len: usize) -> Vec<Vec<f64>> {
        delays.iter().map(|&d| (0..len).map(|j| if j >= d && j - d < signal.len() { signal[j - d] } else { 0.0 }).collect()).collect()
    }

    fn noise(len: usize, seed: u64) -> Vec<f64> {
        let mut s = seed;
        (0..len)
            .map(|_| {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (s >> 33) as f64 / (1u64 << 30) as f64 - 1.0
            })
            .collect()
    }

    fn power(x: &[f64]) -> f64 {
        x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64
    }

    #[test]
    fn turns_down_a_noise_from_another_direction() {
        let rate = 16_000;
        let len = rate * 4;
        let quiet = rate; // the first second is the noise alone
        // The "TV": broadband noise from one side, the whole time.
        let tv = arrive(&noise(len, 7).iter().map(|v| v * 3000.0).collect::<Vec<_>>(), &[0, 3, 6, 9], len);
        // The talker: a different noise-like signal from the other side, after the first second.
        let talk_src: Vec<f64> = noise(len, 99).iter().enumerate().map(|(j, v)| if j >= quiet { v * 6000.0 } else { 0.0 }).collect();
        let talk = arrive(&talk_src, &[9, 6, 3, 0], len);
        let mics: Vec<Vec<i16>> = (0..4).map(|i| (0..len).map(|j| (tv[i][j] + talk[i][j]) as i16).collect()).collect();

        let out = mvdr(&mics, 0..quiet);
        let out_tv: Vec<f64> = out.iter().map(|&v| v as f64).collect();
        let mixed: Vec<f64> = mix(&mics).iter().map(|&v| v as f64).collect();
        // The noise alone before anyone talks: the beam should leave far less of it.
        let before = power(&mixed[N..quiet - N]);
        let after = power(&out_tv[N..quiet - N]);
        assert!(after < before / 10.0, "TV {before:.0} → {after:.0}");
        // And keep the talker: the output after the first second stays near the talker's level.
        let talk_at_mic0 = power(&talk[0][quiet + N..]);
        let out_later = power(&out_tv[quiet + N..]);
        assert!(out_later > talk_at_mic0 * 0.5 && out_later < talk_at_mic0 * 2.0, "talk {talk_at_mic0:.0} → {out_later:.0}");
    }

    #[test]
    fn falls_back_to_the_mix_when_too_short() {
        let mics = vec![vec![100i16; 100], vec![300i16; 100]];
        assert_eq!(mvdr(&mics, 0..50), vec![200i16; 100]);
    }

    #[test]
    fn stft_round_trips() {
        let x: Vec<i16> = noise(8000, 3).iter().map(|v| (v * 10000.0) as i16).collect();
        let y = istft(&stft(&x), x.len());
        // The first and last half-window only get one window's weight.
        for j in HOP..x.len() - N {
            assert!((x[j] - y[j]).abs() <= 1, "{j}: {} vs {}", x[j], y[j]);
        }
    }
}
