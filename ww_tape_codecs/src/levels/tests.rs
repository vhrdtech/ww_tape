use super::stretch::StretchError;
use super::*;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Codes of the nine levels, those of two and four first.
const CODES: [u64; 9] = [0, 1, 2, 3, 4, 5, 7, 11, 15];

/// `n` random levels of `width` with the first `levels` of [CODES] on each wire.
fn random_levels(r: &mut Rng, width: SignalWidth, n: usize, levels: u64) -> [Vec<u64>; 4] {
    let mut planes = [(); 4].map(|()| vec![0u64; n * width.words()]);
    for i in 0..n {
        for w in 0..width.wires() {
            let code = CODES[r.below(levels) as usize];
            for (p, plane) in planes.iter_mut().enumerate() {
                plane[i * width.words() + w / 64] |= (code >> p & 1) << (w % 64);
            }
        }
    }
    planes
}

fn planes(p: &[Vec<u64>; 4]) -> Planes<'_> {
    Planes {
        value: &p[0],
        other: Some(&p[1]),
        strength: Some(Strength {
            weak: &p[2],
            special: &p[3],
        }),
    }
}

/// Code and read back; the bytes and what is said beside them.
fn round(width: SignalWidth, ticks: &[i64], p: Planes<'_>) -> (Stretch, Vec<u8>) {
    let mut out = vec![0xAA];
    let s = StretchEncoder::default()
        .encode(width, ticks, p, &mut out)
        .unwrap();
    let bytes = out.split_off(1);
    assert_eq!(out, [0xAA]);
    let mut buf = StretchBuf::default();
    buf.read(&s, &bytes).unwrap();
    assert_eq!(buf.ticks(), ticks);
    let zeros = vec![0; p.value.len()];
    for (got, want) in buf.levels().by_number().iter().zip(p.by_number()) {
        assert_eq!(got.unwrap_or(&zeros), want.unwrap_or(&zeros));
    }
    (s, bytes)
}

fn toggles(n: usize, first: u64) -> Vec<u64> {
    (0..n as u64).map(|i| (i ^ first) & 1).collect()
}

#[test]
fn random_stretches_come_back_equal() {
    let mut r = Rng(1);
    for round_no in 0..600 {
        let wires = [1, 1, 2, 7, 8, 16, 32, 63, 64, 65, 130, 1000][r.below(12) as usize];
        let width = SignalWidth::new(wires).unwrap();
        let n_max = [3, 40, 400, 4096][r.below(4) as usize];
        let n = 1 + r.below(n_max) as usize;
        let n = if wires > 64 { n.min(200) } else { n };
        let unit = [1, 3, 5_000_000][r.below(3) as usize];
        let spread = [1, 2, 9, 5_000][r.below(4) as usize];
        let mut at = r.next() as i64 >> 2;
        let ticks: Vec<i64> = (0..n)
            .map(|_| {
                at += (r.below(spread) * unit) as i64;
                at
            })
            .collect();
        let p = random_levels(&mut r, width, n, [2, 4, 9][round_no % 3]);
        round(width, &ticks, planes(&p));
    }
}

#[test]
fn extreme_ticks_and_widths_come_back_equal() {
    let one = SignalWidth::ONE;
    round(one, &[i64::MIN, i64::MAX], Planes::of_value(&[1, 0]));
    round(one, &[i64::MIN, 0, i64::MAX], Planes::of_value(&[1, 0, 1]));
    round(one, &[5, 5, 5], Planes::of_value(&[1, 0, 1]));
    round(one, &[5, 5, 6, 6, 9], Planes::of_value(&[1, 0, 1, 0, 0]));
    let widest = SignalWidth::new(SIGNAL_WIDTH_MAX).unwrap();
    let n = widest.stretch_changes_max();
    assert_eq!(n, 64);
    let ticks: Vec<i64> = (0..n as i64).collect();
    let p = random_levels(&mut Rng(3), widest, n, 9);
    round(widest, &ticks, planes(&p));
    assert_eq!(SignalWidth::new(0), None);
    assert_eq!(SignalWidth::new(SIGNAL_WIDTH_MAX + 1), None);
}

#[test]
fn each_line_takes_its_small_form() {
    let one = SignalWidth::ONE;
    let n = STRETCH_CHANGES_MAX;
    let clock: Vec<i64> = (0..n as i64).map(|i| i * 5_000_000).collect();
    let (_, bytes) = round(one, &clock, Planes::of_value(&toggles(n, 1)));
    assert_eq!(bytes.len(), 5, "a clock is its step");
    let mut r = Rng(5);
    let mut at = 0;
    let noise: Vec<i64> = (0..n)
        .map(|_| {
            at += 2_000_000 * (1 + r.next().trailing_zeros() as i64);
            at
        })
        .collect();
    let (s, bytes) = round(one, &noise, Planes::of_value(&toggles(n, 0)));
    let samples = ((s.last - s.first) / 2_000_000) as usize;
    assert!(bytes.len() <= samples / 8 + 8, "marks bound a noisy line");
    let word = SignalWidth::new(32).unwrap();
    let counter: Vec<u64> = (0..n as u64)
        .map(|i| (0xFFFF_FF00 + i) & 0xFFFF_FFFF)
        .collect();
    let (_, bytes) = round(word, &clock, Planes::of_value(&counter));
    assert!(bytes.len() * 8 < n * 2, "a counter is its differences");
}

/// Identical changes at other times have identical bytes, and an inverted line has others.
#[test]
fn equal_shapes_have_equal_bytes() {
    let one = SignalWidth::ONE;
    let a = [0, 3, 4, 9, 20];
    let b = a.map(|t| t + 1_000);
    let (_, x) = round(one, &a, Planes::of_value(&toggles(5, 0)));
    let (_, y) = round(one, &b, Planes::of_value(&toggles(5, 0)));
    let (_, z) = round(one, &a, Planes::of_value(&toggles(5, 1)));
    assert_eq!(x, y);
    assert_ne!(x, z);
}

#[test]
fn an_encoder_refuses_what_is_no_stretch() {
    let mut e = StretchEncoder::default();
    let mut out = vec![];
    let one = SignalWidth::ONE;
    let two = SignalWidth::new(2).unwrap();
    let mut go = |w, t: &[i64], p: Planes<'_>| e.encode(w, t, p, &mut out).unwrap_err();
    assert_eq!(go(one, &[], Planes::of_value(&[])), StretchError::Count);
    assert_eq!(
        go(one, &[2, 1], Planes::of_value(&[0, 1])),
        StretchError::Ticks
    );
    let levels = |e| StretchError::Levels(e);
    assert_eq!(
        go(one, &[1], Planes::of_value(&[0, 1])),
        levels(LevelsError::PlaneLength)
    );
    assert_eq!(
        go(two, &[1], Planes::of_value(&[4])),
        levels(LevelsError::PastWidth)
    );
    for code in 0..16u64 {
        let p = [0, 1, 2, 3].map(|b| vec![code >> b & 1]);
        let ok = planes(&p).check(one);
        assert_eq!(ok.is_ok(), CODES.contains(&code), "{code}");
        if let Ok(set) = ok {
            assert_eq!(set.bits(), 1 << code);
        }
    }
    let n = STRETCH_CHANGES_MAX + 1;
    let ticks: Vec<i64> = (0..n as i64).collect();
    assert_eq!(
        go(one, &ticks, Planes::of_value(&toggles(n, 0))),
        StretchError::Count
    );
    assert!(out.is_empty(), "an error appends nothing");
}

/// Any byte changed or cut: an error or other changes that are well formed, never a panic, and the ticks stay within
/// the stretch's own.
#[test]
fn changed_bytes_never_leave_the_stretch() {
    let mut r = Rng(9);
    let mut buf = StretchBuf::default();
    for k in 0..60 {
        let width = SignalWidth::new([1, 1, 9, 32, 70][k % 5]).unwrap();
        let n = 1 + r.below(300) as usize;
        let mut at = 0;
        let ticks: Vec<i64> = (0..n)
            .map(|_| {
                at += r.below(6) as i64 * 10;
                at
            })
            .collect();
        let p = random_levels(&mut r, width, n, [2, 4, 9][k % 3]);
        let (s, bytes) = round(width, &ticks, planes(&p));
        for _ in 0..400 {
            let mut b = bytes.clone();
            let i = r.below(b.len() as u64) as usize;
            b[i] ^= 1 << r.below(8);
            if r.below(4) == 0 {
                b.truncate(i);
            }
            if buf.read(&s, &b).is_ok() {
                assert_eq!(buf.ticks().len(), n);
                assert!(buf.ticks().is_sorted());
                assert_eq!((buf.ticks()[0], buf.ticks()[n - 1]), (s.first, s.last));
            } else {
                assert_eq!(buf.ticks(), []);
            }
        }
    }
}
