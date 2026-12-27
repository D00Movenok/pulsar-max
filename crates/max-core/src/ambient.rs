//! The ambient-light dimming factor of upstream pulsar (`pulsar-core/src/ambient.rs`), ported.

/// Ambient-light dimming factor shared by the clock and the LED ring: log-shaped (dark room
/// ~0.02, 10 lx ~0.4, >= 500 lx full), low-pass filtered, with hysteresis so that sensor noise
/// around a step boundary does not make the LEDs flicker between two levels.
#[derive(Clone, Debug)]
pub struct AmbientDimmer {
    smooth: f32,
    out: f32,
    primed: bool,
}

/// ~6 s time constant at one reading per 2 s.
const ALPHA: f32 = 0.3;
const HYSTERESIS: f32 = 0.03;

impl Default for AmbientDimmer {
    fn default() -> Self {
        Self::new()
    }
}

impl AmbientDimmer {
    pub fn new() -> Self {
        Self {
            smooth: 1.0,
            out: 1.0,
            primed: false,
        }
    }

    /// Feeds a lux reading (polled every ~2 s); true if `factor()` changed.
    pub fn update(&mut self, lux: f32) -> bool {
        let a = (1.0 + lux.max(0.0)).log10() / 501f32.log10();
        // The C++ station builds (clang -ffp-contract=on, aarch64 / cortex-a53) fused both
        // `a + b * c` below into one FMA; mul_add keeps their rounding.
        let target = a.min(1.0).mul_add(0.98, 0.02);
        self.smooth = if self.primed {
            (target - self.smooth).mul_add(ALPHA, self.smooth)
        } else {
            target
        };
        if self.primed && (self.smooth - self.out).abs() <= HYSTERESIS {
            return false;
        }
        self.primed = true;
        self.out = self.smooth;
        true
    }

    /// 1 until the first reading.
    pub fn factor(&self) -> f32 {
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn first_reading_applies_at_once() {
        let mut d = AmbientDimmer::new();
        assert_eq!(d.factor(), 1.0);
        assert!(d.update(0.0));
        assert!(close(d.factor(), 0.02));

        let mut d = AmbientDimmer::new();
        assert!(d.update(1000.0));
        assert!(close(d.factor(), 1.0));
        // Negative readings count as darkness.
        let mut d = AmbientDimmer::new();
        assert!(d.update(-5.0));
        assert!(close(d.factor(), 0.02));
    }

    #[test]
    fn later_readings_are_smoothed() {
        let mut d = AmbientDimmer::new();
        d.update(500.0);
        assert!(d.update(0.0));
        assert!(close(d.factor(), 1.0 + 0.3 * (0.02 - 1.0)));
        assert!(d.update(0.0));
        assert!(close(d.factor(), 0.706 + 0.3 * (0.02 - 0.706)));
    }

    #[test]
    fn hysteresis_holds_small_changes() {
        let mut d = AmbientDimmer::new();
        d.update(0.0);
        // 0.5 lx targets ~0.0839: the first step moves the smoothed value only ~0.019.
        assert!(!d.update(0.5));
        assert!(close(d.factor(), 0.02));
        // The second step accumulates past 0.03 from the shown value.
        assert!(d.update(0.5));
        assert!(close(d.factor(), 0.0526));
        // Small steps back down stay within the band again.
        assert!(!d.update(0.4));
        assert!(close(d.factor(), 0.0526));
    }

    /// Readings where the fused and the unfused arithmetic round differently, as in the C++
    /// `AmbientDimmer` built with FMA contraction. `log10f` is the platform's (glibc and zig's
    /// compiler_rt differ by an ulp at times, as upstream's comment notes), so the expected bits
    /// are computed here with the same two expressions: the reading must land on the fused one,
    /// and at least one of them must tell the two apart on this host.
    #[test]
    fn rounds_like_the_fused_cxx_build() {
        let target = |lux: f32| ((1.0 + lux.max(0.0)).log10() / 501f32.log10()).min(1.0);
        // One reading.
        let mut tells_apart = false;
        for lux in [0x3c93_74bdu32, 0x3d07_2b02] {
            let lux = f32::from_bits(lux);
            let a = target(lux);
            let mut d = AmbientDimmer::new();
            d.update(lux);
            assert_eq!(
                d.factor().to_bits(),
                a.mul_add(0.98, 0.02).to_bits(),
                "lux {lux}"
            );
            tells_apart |= a.mul_add(0.98, 0.02).to_bits() != (a * 0.98 + 0.02).to_bits();
        }
        assert!(
            tells_apart,
            "no single reading tells the fused result from the unfused one here"
        );
        // One reading of darkness first.
        let mut tells_apart = false;
        for lux in [0x3f9e_b852u32, 0x3f63_d70a] {
            let lux = f32::from_bits(lux);
            let a = target(lux).mul_add(0.98, 0.02);
            let mut d = AmbientDimmer::new();
            d.update(0.0);
            d.update(lux);
            assert_eq!(
                d.factor().to_bits(),
                (a - 0.02).mul_add(ALPHA, 0.02).to_bits(),
                "lux {lux} after darkness"
            );
            tells_apart |=
                (a - 0.02).mul_add(ALPHA, 0.02).to_bits() != ((a - 0.02) * ALPHA + 0.02).to_bits();
        }
        assert!(
            tells_apart,
            "no reading after darkness tells the fused result from the unfused one here"
        );
    }
}
