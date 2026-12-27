// xfwl4 -- Wayland compositor for the Xfce Desktop Environment
//
// Copyright (C) 2026 Brian Tarricone <brian@tarricone.org>
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <https://www.gnu.org/licenses/>.

/// A color, straight alpha
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba32F {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hlsa32F {
    pub hue: f32,
    pub lightness: f32,
    pub saturation: f32,
    pub alpha: f32,
}

impl Rgba32F {
    #[inline]
    pub const fn new(red: f32, green: f32, blue: f32, alpha: f32) -> Self {
        Self { red, green, blue, alpha }
    }

    #[inline]
    pub const fn from_f64(red: f64, green: f64, blue: f64, alpha: f64) -> Self {
        Self::new(red as f32, green as f32, blue as f32, alpha as f32)
    }

    #[inline]
    pub const fn from_u8(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self::new(red as f32 / 255., green as f32 / 255., blue as f32 / 255., alpha as f32 / 255.)
    }

    #[inline]
    pub const fn as_u16(&self) -> (u16, u16, u16, u16) {
        #[inline]
        const fn to_u16(c: f32) -> u16 {
            (c.clamp(0., 1.) * u16::MAX as f32).round() as u16
        }
        (to_u16(self.red), to_u16(self.green), to_u16(self.blue), to_u16(self.alpha))
    }

    #[inline]
    pub const fn as_f64(&self) -> (f64, f64, f64, f64) {
        (self.red as f64, self.green as f64, self.blue as f64, self.alpha as f64)
    }
}

impl Hlsa32F {
    pub fn shade(&self, multiplier: f32) -> Self {
        Self {
            hue: self.hue,
            lightness: (self.lightness * multiplier).clamp(0., 1.),
            saturation: (self.saturation * multiplier).clamp(0., 1.),
            alpha: self.alpha,
        }
    }
}

impl From<Rgba32F> for Hlsa32F {
    fn from(value: Rgba32F) -> Self {
        let max = value.red.max(value.green).max(value.blue);
        let min = value.red.min(value.green).min(value.blue);

        let lightness = (max + min) / 2.;

        let saturation = if max != min {
            if lightness <= 0.5 {
                (max - min) / (max + min)
            } else {
                (max - min) / (2. - max - min)
            }
        } else {
            0.
        };

        let hue = if max != min {
            let delta = max - min;
            let h = 60.
                * if value.red == max {
                    (value.green - value.blue) / delta
                } else if value.green == max {
                    2. + (value.blue - value.red) / delta
                } else if value.blue == max {
                    4. + (value.red - value.green) / delta
                } else {
                    0.
                };

            if h < 0. { h + 360. } else { h }
        } else {
            0.
        };

        Self {
            hue,
            lightness,
            saturation,
            alpha: value.alpha,
        }
    }
}

impl From<Hlsa32F> for Rgba32F {
    fn from(value: Hlsa32F) -> Self {
        if value.saturation == 0. {
            Self::new(value.lightness, value.lightness, value.lightness, value.alpha)
        } else {
            let m2 = if value.lightness <= 0.5 {
                value.lightness * (1. + value.saturation)
            } else {
                value.lightness + value.saturation - value.lightness * value.saturation
            };
            let m1 = 2. * value.lightness - m2;

            let conv_color_from = |v: f32| {
                // Ensures 'v' is in 0..360 by wrapping, not clamping.
                let v = ((v % 360.) + 360.) % 360.;
                if v < 60. {
                    m1 + (m2 - m1) * v / 60.
                } else if v < 180. {
                    m2
                } else if v < 240. {
                    m1 + (m2 - m1) * (240. - v) / 60.
                } else {
                    m1
                }
            };

            Self::new(
                conv_color_from(value.hue + 120.),
                conv_color_from(value.hue),
                conv_color_from(value.hue - 120.),
                value.alpha,
            )
        }
    }
}
