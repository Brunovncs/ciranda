//! Tames a camera that overexposes: cheap ones have an automatic exposure that washes the picture
//! out and no control to turn it down. The bright tones come down along a curve measured on such a
//! camera, between the frames it sends before its exposure kicks in and those after, with a little
//! of the warmth and colour the excess light took. What was burnt to white stays flat.

/// Where each tone goes at full strength, evenly spaced from black to white.
const CURVE: [f32; 18] =
    [0., 0.063, 0.118, 0.165, 0.204, 0.235, 0.257, 0.276, 0.299, 0.324, 0.345, 0.369, 0.4, 0.439, 0.488, 0.527, 0.643, 0.86];

/// The strongest setting; none of it at 0.
pub const MAX: u32 = 100;

pub struct Softener {
    amount: u32,
    /// A tone of red, green and blue to its softened one.
    tables: [[u8; 256]; 3],
    /// How far a colour is from its grey afterwards, in 256ths.
    saturation: i32,
}

impl Softener {
    pub fn new() -> Softener {
        Softener { amount: 0, tables: [[0; 256]; 3], saturation: 256 }
    }

    /// Takes the strength to use from now on; whether there is anything to do at it.
    pub fn set(&mut self, amount: u32) -> bool {
        let amount = amount.min(MAX);
        if amount != self.amount {
            self.amount = amount;
            let a = amount as f32 / MAX as f32;
            let gains = [1. + 0.07 * a, 1., 1. - 0.09 * a].map(|warmth| warmth * (1. - 0.12 * a));
            for (table, gain) in self.tables.iter_mut().zip(gains) {
                for (i, out) in table.iter_mut().enumerate() {
                    let x = i as f32 / 255.;
                    let tone = x + 0.9 * a * (curve(x) - x);
                    *out = (tone * gain * 255.).round().clamp(0., 255.) as u8;
                }
            }
            self.saturation = (256. * (1. + 0.24 * a)) as i32;
        }
        amount > 0
    }

    /// Softens an RGBA picture where it is.
    pub fn apply(&self, rgba: &mut [u8]) {
        let [red, green, blue] = &self.tables;
        for p in rgba.as_chunks_mut::<4>().0 {
            let c = [red[p[0] as usize], green[p[1] as usize], blue[p[2] as usize]].map(i32::from);
            let grey = (54 * c[0] + 183 * c[1] + 19 * c[2]) >> 8;
            for (out, c) in p.iter_mut().zip(c) {
                *out = (grey + (((c - grey) * self.saturation) >> 8)).clamp(0, 255) as u8;
            }
        }
    }
}

fn curve(x: f32) -> f32 {
    let at = x * (CURVE.len() - 1) as f32;
    let i = (at as usize).min(CURVE.len() - 2);
    CURVE[i] + (CURVE[i + 1] - CURVE[i]) * (at - i as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn soften(amount: u32, px: [u8; 3]) -> [u8; 3] {
        let mut s = Softener::new();
        assert!(s.set(amount));
        let mut rgba = [px[0], px[1], px[2], 255];
        s.apply(&mut rgba);
        assert_eq!(rgba[3], 255);
        [rgba[0], rgba[1], rgba[2]]
    }

    #[test]
    fn off_there_is_nothing_to_do() {
        let mut s = Softener::new();
        assert!(!s.set(0));
        assert!(s.set(40));
        assert!(!s.set(0));
    }

    #[test]
    fn half_way_the_washed_out_tones_come_down_and_black_stays() {
        assert_eq!(soften(50, [0; 3]), [0; 3]);
        for (tone, to) in [(176, 133u8), (250, 215)] {
            let [r, g, b] = soften(50, [tone; 3]);
            assert!(g.abs_diff(to) <= 4, "{tone}: {g}");
            assert!(r > g && g > b, "a little warmer: {r} {g} {b}");
        }
    }

    #[test]
    fn brighter_never_comes_out_darker() {
        for amount in [1, 50, MAX, 500] {
            let greens: Vec<u8> = (0..=255).map(|i| soften(amount, [i; 3])[1]).collect();
            // Whole levels of three channels mixed: rounding may cost one, never more.
            assert!(greens.windows(2).all(|w| w[0] <= w[1] + 1), "{amount}: {greens:?}");
        }
    }
}
