pub const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

type V = (f32, f32);
type Rgb = [f32; 3];

const WHITE: Rgb = [1.0, 1.0, 1.0];
const SKY: Rgb = [0.435, 0.827, 1.0];
const AZURE: Rgb = [0.184, 0.490, 1.0];
const INDIGO: Rgb = [0.290, 0.184, 0.839];
const DEEP: Rgb = [0.055, 0.086, 0.353];
const SHADE: Rgb = [0.420, 0.540, 0.900];
const LIGHT: V = (-0.5547, -0.8321);
const SQUIRCLE: f32 = 5.0;

#[derive(Clone, Copy, PartialEq)]
enum Detail {
    Small,
    Medium,
    Large,
}

struct Art {
    px: f32,
    half: f32,
    margin_px: f32,
    detail: Detail,
    lens: V,
    outer: f32,
    ring: f32,
    tip: V,
    grip: f32,
}

fn sub(a: V, b: V) -> V {
    (a.0 - b.0, a.1 - b.1)
}

fn dot(a: V, b: V) -> f32 {
    a.0 * b.0 + a.1 * b.1
}

fn length(v: V) -> f32 {
    dot(v, v).sqrt()
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn segment(p: V, a: V, b: V) -> f32 {
    let pa = sub(p, a);
    let ba = sub(b, a);
    let h = (dot(pa, ba) / dot(ba, ba)).clamp(0.0, 1.0);
    length((pa.0 - ba.0 * h, pa.1 - ba.1 * h))
}

fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b + (a - b) * h - k * h * (1.0 - h)
}

fn over(dst: &mut [f32; 4], color: Rgb, alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    for channel in 0..3 {
        dst[channel] = color[channel] * alpha + dst[channel] * (1.0 - alpha);
    }
    dst[3] = alpha + dst[3] * (1.0 - alpha);
}

impl Art {
    fn new(size: u32) -> Self {
        let detail = match size {
            0..=24 => Detail::Small,
            25..=40 => Detail::Medium,
            _ => Detail::Large,
        };
        let margin_px = match detail {
            Detail::Small => 0.0,
            _ if size >= 128 => (size as f32 * 0.055).round(),
            _ => 1.0,
        };
        let px = 1.0 / size as f32;
        let half = 0.5 - margin_px * px;
        let (lens, outer, ring, tip, grip) = match detail {
            Detail::Small => ((-0.10, -0.10), 0.58, 0.23, (0.60, 0.60), 0.135),
            Detail::Medium => ((-0.11, -0.11), 0.54, 0.18, (0.60, 0.60), 0.125),
            Detail::Large => ((-0.12, -0.12), 0.50, 0.15, (0.58, 0.58), 0.11),
        };
        Self {
            px,
            half,
            margin_px,
            detail,
            lens,
            outer,
            ring,
            tip,
            grip,
        }
    }

    fn body(&self, p: V) -> (f32, V) {
        let x = (p.0 - 0.5).abs() / self.half;
        let y = (p.1 - 0.5).abs() / self.half;
        let norm = (x.powf(SQUIRCLE) + y.powf(SQUIRCLE)).powf(1.0 / SQUIRCLE);
        if norm < 1e-6 {
            return (-self.half, (0.0, -1.0));
        }
        let gx = (x / norm).powf(SQUIRCLE - 1.0);
        let gy = (y / norm).powf(SQUIRCLE - 1.0);
        let g = (gx * gx + gy * gy).sqrt().max(1e-6);
        let sx = if p.0 < 0.5 { -1.0 } else { 1.0 };
        let sy = if p.1 < 0.5 { -1.0 } else { 1.0 };
        ((norm - 1.0) * self.half / g, (sx * gx / g, sy * gy / g))
    }

    fn cover(&self, d: f32) -> f32 {
        (0.5 - d * self.half / self.px).clamp(0.0, 1.0)
    }

    fn magnifier(&self, q: V) -> f32 {
        let middle = self.outer - self.ring / 2.0;
        let ring = (length(sub(q, self.lens)) - middle).abs() - self.ring / 2.0;
        let diagonal = std::f32::consts::FRAC_1_SQRT_2;
        let reach = self.outer - self.ring + self.grip + 0.01;
        let start = (
            self.lens.0 + reach * diagonal,
            self.lens.1 + reach * diagonal,
        );
        let handle = segment(q, start, self.tip) - self.grip;
        smooth_min(ring, handle, 0.035)
    }

    fn magnifier_normal(&self, q: V) -> V {
        let e = 0.5 * self.px / self.half;
        let dx = self.magnifier((q.0 + e, q.1)) - self.magnifier((q.0 - e, q.1));
        let dy = self.magnifier((q.0, q.1 + e)) - self.magnifier((q.0, q.1 - e));
        let l = (dx * dx + dy * dy).sqrt();
        if l < 1e-9 {
            (0.0, -1.0)
        } else {
            (dx / l, dy / l)
        }
    }

    fn chevron(&self, q: V) -> f32 {
        let (cx, cy) = (self.lens.0 + 0.025, self.lens.1);
        let a = (cx - 0.07, cy - 0.15);
        let b = (cx + 0.08, cy);
        let c = (cx - 0.07, cy + 0.15);
        let stroke = if self.detail == Detail::Large {
            0.05
        } else {
            0.065
        };
        segment(q, a, b).min(segment(q, b, c)) - stroke
    }

    fn background(q: V) -> Rgb {
        let t = (0.64 * (q.1 + 1.0) / 2.0 + 0.36 * (q.0 + 1.0) / 2.0).clamp(0.0, 1.0);
        let base = if t < 0.5 {
            mix(SKY, AZURE, t / 0.5)
        } else {
            mix(AZURE, INDIGO, (t - 0.5) / 0.5)
        };
        let glow = (1.0 - length(sub(q, (-0.65, -0.95))) / 1.5).max(0.0);
        mix(base, WHITE, 0.35 * glow * glow)
    }

    fn lens_glass(&self, q: V) -> Rgb {
        let inner = self.outer - self.ring;
        let offset = sub(q, self.lens);
        let refracted = (self.lens.0 + offset.0 * 0.8, self.lens.1 + offset.1 * 0.8);
        let mut color = mix(Self::background(refracted), WHITE, 0.22);
        let r = length(offset);
        if r > 1e-6 {
            let facing = dot((offset.0 / r, offset.1 / r), LIGHT);
            let cast = smoothstep(inner - 0.12, inner, r) * facing.max(0.0);
            color = mix(color, DEEP, 0.32 * cast);
            let exit = smoothstep(inner - 0.16, inner - 0.02, r) * (-facing).max(0.0).powi(2);
            color = mix(color, WHITE, 0.42 * exit);
        }
        color
    }

    fn magnifier_glass(&self, q: V, distance: f32) -> Rgb {
        if self.detail == Detail::Small {
            return WHITE;
        }
        let top = self.lens.1 - self.outer;
        let bottom = self.tip.1 + self.grip;
        let t = ((q.1 - top) / (bottom - top)).clamp(0.0, 1.0);
        let frost = if self.detail == Detail::Large {
            0.84 - 0.12 * t
        } else {
            0.93 - 0.08 * t
        };
        let mut color = mix(Self::background(q), WHITE, frost);
        let (bevel, edge) = if self.detail == Detail::Large {
            (0.06, 1.3 * self.px / self.half)
        } else {
            (0.07, 0.9 * self.px / self.half)
        };
        let depth = -distance;
        let band = 1.0 - smoothstep(0.0, bevel, depth);
        let rim = 1.0 - smoothstep(0.0, edge, depth);
        let lit = dot(self.magnifier_normal(q), LIGHT);
        color = mix(color, WHITE, band * lit.max(0.0) * 0.6);
        color = mix(color, SHADE, band * (-lit).max(0.0) * 0.5);
        mix(color, WHITE, rim * (0.25 + 0.75 * lit.max(0.0)))
    }

    fn interior(&self, q: V) -> Rgb {
        let mut color = Self::background(q);
        if self.detail == Detail::Small {
            return mix(color, WHITE, self.cover(self.magnifier(q)));
        }
        let (lift, blur, strength) = if self.detail == Detail::Large {
            (0.04, 0.07, 0.35)
        } else {
            (0.04, 0.05, 0.25)
        };
        let shadow = self.magnifier((q.0, q.1 - lift));
        color = mix(
            color,
            DEEP,
            strength * (1.0 - smoothstep(-blur, blur, shadow)),
        );
        let lens = length(sub(q, self.lens)) - (self.outer - self.ring * 0.5);
        let lens_cover = self.cover(lens);
        if lens_cover > 0.0 {
            color = mix(color, self.lens_glass(q), lens_cover);
        }
        if self.detail == Detail::Large {
            let shadow = self.chevron((q.0, q.1 - 0.025));
            color = mix(
                color,
                DEEP,
                0.26 * (1.0 - smoothstep(-0.035, 0.035, shadow)),
            );
        }
        color = mix(color, WHITE, self.cover(self.chevron(q)));
        let distance = self.magnifier(q);
        let glass_cover = self.cover(distance);
        if glass_cover > 0.0 {
            color = mix(color, self.magnifier_glass(q, distance), glass_cover * 0.96);
        }
        color
    }

    fn shade(&self, p: V) -> [f32; 4] {
        let mut out = [0.0; 4];
        if self.margin_px >= 6.0 {
            let lift = self.margin_px * 0.25 * self.px;
            let blur = self.margin_px * 0.45 * self.px;
            let (distance, _) = self.body((p.0, p.1 - lift));
            over(
                &mut out,
                [0.0, 0.0, 0.05],
                0.30 * (1.0 - smoothstep(-blur, blur * 1.5, distance)),
            );
        }
        let (distance, normal) = self.body(p);
        let cover = (0.5 - distance / self.px).clamp(0.0, 1.0);
        if cover <= 0.0 {
            return out;
        }
        let q = ((p.0 - 0.5) / self.half, (p.1 - 0.5) / self.half);
        let mut color = self.interior(q);
        if self.detail != Detail::Small {
            let rim = (self.px * 1.2).max(0.012);
            let band = 1.0 - smoothstep(0.0, rim, -distance);
            let lit = dot(normal, LIGHT);
            let glow = 0.12 + 0.55 * lit.max(0.0).powf(1.5) + 0.22 * (-lit).max(0.0).powf(1.5);
            color = mix(color, WHITE, band * glow);
        }
        over(&mut out, color, cover);
        out
    }
}

pub fn pixels(size: u32) -> Vec<u8> {
    let art = Art::new(size);
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let p = (
                (x as f32 + 0.5) / size as f32,
                (y as f32 + 0.5) / size as f32,
            );
            let [r, g, b, a] = art.shade(p);
            let straight = |value: f32| {
                if a > 0.0 {
                    (value / a * 255.0).round().clamp(0.0, 255.0) as u8
                } else {
                    0
                }
            };
            out.extend_from_slice(&[
                straight(b),
                straight(g),
                straight(r),
                (a * 255.0).round() as u8,
            ]);
        }
    }
    out
}

pub fn ico() -> Vec<u8> {
    let images: Vec<(u32, Vec<u8>)> = ICO_SIZES
        .iter()
        .map(|&size| {
            let pixels = pixels(size);
            let mut image = Vec::new();
            image.extend_from_slice(&40u32.to_le_bytes());
            image.extend_from_slice(&(size as i32).to_le_bytes());
            image.extend_from_slice(&(size as i32 * 2).to_le_bytes());
            image.extend_from_slice(&1u16.to_le_bytes());
            image.extend_from_slice(&32u16.to_le_bytes());
            image.extend_from_slice(&[0; 24]);
            for row in (0..size).rev() {
                let start = (row * size * 4) as usize;
                image.extend_from_slice(&pixels[start..start + (size * 4) as usize]);
            }
            let mask_row = size.div_ceil(32) * 4;
            image.extend(std::iter::repeat_n(0u8, (mask_row * size) as usize));
            (size, image)
        })
        .collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (size, image) in &images {
        let dimension = if *size >= 256 { 0 } else { *size as u8 };
        out.extend_from_slice(&[dimension, dimension, 0, 0]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&(image.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += image.len() as u32;
    }
    for (_, image) in images {
        out.extend_from_slice(&image);
    }
    out
}
