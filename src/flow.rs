//! The moving background, ported from the hero shader on llm.recurse.com
//! (`/static/core/hero.js`): value-noise fbm warped three times, in that page's
//! dark-mode greens and blue, fading at the bottom into the page colour.
//!
//! Each terminal cell is drawn as `▀` with the top sample in the foreground and
//! the bottom sample in the background, which doubles the vertical resolution.
//! The shader's pointer wake is left out; a popup has no pointer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

pub type Rgb = [f32; 3];

// --shader-base, --shader-a and --shader-b in the page's dark scheme.
const BASE: Rgb = rgb(0x0f, 0x24, 0x1a);
const GREEN: Rgb = rgb(0x1d, 0x6b, 0x40);
const BLUE: Rgb = rgb(0x1a, 0x48, 0x64);
/// The page's `--bg`, which the band fades into.
pub const FLOOR: Rgb = rgb(0x14, 0x18, 0x18);

/// The colors currently on screen. A cell is repainted only once the field
/// has drifted past `THRESHOLD` from what it shows, so a frame touches a
/// fraction of the screen instead of nearly all of it.
#[derive(Default)]
pub struct Field {
    area: Rect,
    shown: Vec<[[u8; 3]; 2]>,
    grid: Vec<Rgb>,
}

/// Largest per-channel drift, out of 255, before a cell is redrawn. Neighbouring
/// cells differ by only a level or two, so anything coarser shows as patches.
const THRESHOLD: i16 = 2;
/// The field is sampled every `STEP` half-cells and interpolated between.
/// Even the finest octave spans several half-cells, so this is invisible.
const STEP: usize = 2;

impl Field {
    /// Paint the field over `area` at time `t` seconds.
    pub fn paint(&mut self, buf: &mut Buffer, area: Rect, t: f32) {
        let fresh = self.area != area;
        if fresh {
            self.area = area;
            self.shown = vec![[[0; 3]; 2]; area.area() as usize];
        }
        // Half-cells are roughly square, so they stand in for pixels.
        let (w, rows) = (area.width as usize, area.height as usize * 2);
        let (gw, gh) = (w / STEP + 2, rows / STEP + 2);
        let aspect = w as f32 / rows as f32;
        self.grid.clear();
        for gy in 0..gh {
            for gx in 0..gw {
                // gl_FragCoord counts up from the bottom
                let u = (gx * STEP) as f32 / w as f32;
                let v = 1.0 - (gy * STEP) as f32 / rows as f32;
                self.grid.push(shade(u, v, aspect, t));
            }
        }
        let at = |x: usize, y: usize| -> Rgb {
            let (fx, fy) = (x as f32 / STEP as f32, y as f32 / STEP as f32);
            let (x0, y0) = (fx as usize, fy as usize);
            let (kx, ky) = (fx - x0 as f32, fy - y0 as f32);
            let g = |i: usize, j: usize| self.grid[j * gw + i];
            let top = mix(g(x0, y0), g(x0 + 1, y0), kx);
            let bottom = mix(g(x0, y0 + 1), g(x0 + 1, y0 + 1), kx);
            mix(top, bottom, ky)
        };

        for i in 0..w * area.height as usize {
            let (cx, cy) = (i % w, i / w);
            for half in 0..2 {
                let c = to_u8(at(cx, cy * 2 + half));
                if fresh || drift(self.shown[i][half], c) > THRESHOLD {
                    self.shown[i][half] = c;
                }
            }
            let [top, bottom] = self.shown[i];
            let cell = &mut buf[(area.x + cx as u16, area.y + cy as u16)];
            cell.set_symbol("▀");
            cell.set_fg(Color::Rgb(top[0], top[1], top[2]));
            cell.set_bg(Color::Rgb(bottom[0], bottom[1], bottom[2]));
        }
    }
}

/// The shader's `DRAW` program for one point. `u, v` are in 0..1 with `v` up.
fn shade(u: f32, v: f32, aspect: f32, time: f32) -> Rgb {
    let p = (u * aspect, v);
    let t = time * 0.05;
    let q = (
        fbm(p.0 * 1.4 + t, p.1 * 1.4 - t * 0.6),
        fbm(p.0 * 1.4 + 5.2 - t * 0.8, p.1 * 1.4 + 1.3 - t * 0.8),
    );
    let r = (
        fbm(p.0 * 1.2 + 3.0 * q.0 + 1.7 + t * 0.9, p.1 * 1.2 + 3.0 * q.1 + 9.2 + t * 0.9),
        fbm(p.0 * 1.2 + 3.0 * q.0 + 8.3 - t * 0.7, p.1 * 1.2 + 3.0 * q.1 + 2.8 - t * 0.7),
    );
    let w = (
        fbm(p.0 + 2.5 * r.0 + t * 0.4, p.1 + 2.5 * r.1 + t * 0.4),
        fbm(p.0 + 2.5 * r.0 + 4.1 - t * 0.3, p.1 + 2.5 * r.1 + 7.7 - t * 0.3),
    );
    let f = fbm(p.0 * 1.05 + 2.6 * w.0, p.1 * 1.05 + 2.6 * w.1);

    let mut col = mix(BASE, GREEN, smoothstep(0.3, 0.85, f) * 0.85);
    col = mix(col, BLUE, smoothstep(0.35, 0.95, w.1) * 0.65);
    let glow = smoothstep(0.55, 0.95, f * 0.6 + w.0 * 0.5).powi(3) * 0.18;
    col = col.map(|c| c + glow);

    // a soft, slightly uneven fade into the page at the bottom
    let edge = v + (fbm(u * 2.5 + t, v * 2.0) - 0.5) * 0.12;
    mix(FLOOR, col, smoothstep(0.0, 0.45, edge))
}

/// The shader uses 5 octaves on a canvas of a couple of thousand pixels. A
/// terminal gives ~150 columns, where octaves 4 and 5 are finer than a cell
/// and only alias into jagged blocks, so stop at 3.
const OCTAVES: usize = 3;

fn fbm(mut x: f32, mut y: f32) -> f32 {
    let (mut v, mut a) = (0.0, 0.5);
    for _ in 0..OCTAVES {
        v += a * noise(x, y);
        x *= 2.03;
        y *= 2.03;
        a *= 0.5;
    }
    v
}

/// Value noise in 0..1, smoothly interpolated between lattice points.
fn noise(x: f32, y: f32) -> f32 {
    let (ix, iy) = (x.floor(), y.floor());
    let (fx, fy) = (x - ix, y - iy);
    let (ux, uy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (i, j) = (ix as i32, iy as i32);
    let a = mix1(hash(i, j), hash(i + 1, j), ux);
    let b = mix1(hash(i, j + 1), hash(i + 1, j + 1), ux);
    mix1(a, b, uy)
}

/// The shader hashes with `fract(sin(..) * 43758.5)`, which only looks random
/// at GPU precision. An integer hash gives the same kind of lattice on a CPU.
fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841);
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^= h >> 15;
    (h & 0x00ff_ffff) as f32 / 16_777_216.0
}

fn to_u8(c: Rgb) -> [u8; 3] {
    c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn drift(a: [u8; 3], b: [u8; 3]) -> i16 {
    (0..3).map(|k| (a[k] as i16 - b[k] as i16).abs()).max().unwrap_or(0)
}

pub fn color(c: Rgb) -> Color {
    let [r, g, b] = to_u8(c);
    Color::Rgb(r, g, b)
}

pub fn from_color(c: Color) -> Rgb {
    match c {
        Color::Rgb(r, g, b) => [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0],
        _ => FLOOR,
    }
}

pub const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]
}

pub fn mix(a: Rgb, b: Rgb, k: f32) -> Rgb {
    let k = k.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k]
}

fn mix1(a: f32, b: f32, k: f32) -> f32 {
    a + (b - a) * k
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tools {
    use super::*;

    /// One still frame as a PPM, for checking the look without a terminal.
    /// `TEND_PPM=flow.ppm cargo test --release -- --ignored write_ppm`
    #[test]
    #[ignore]
    fn write_ppm() {
        let (w, h) = (160usize, 64usize);
        let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
        for y in 0..h {
            for x in 0..w {
                let c = shade(x as f32 / w as f32, 1.0 - y as f32 / h as f32, w as f32 / h as f32, 12.0);
                out.extend(to_u8(c));
            }
        }
        let path = std::env::var("TEND_PPM").unwrap_or_else(|_| "flow.ppm".into());
        std::fs::write(path, out).unwrap();
    }

    /// Paint time and how many cells change per frame, which is what tmux pays for.
    #[test]
    #[ignore]
    fn paint_cost() {
        let area = Rect::new(0, 0, 160, 32);
        let fps = 12.0;
        let mut field = Field::default();
        let mut prev = Buffer::empty(area);
        field.paint(&mut prev, area, 12.0);
        let (mut changed, frames) = (0, 60);
        let start = std::time::Instant::now();
        for i in 1..=frames {
            let mut next = Buffer::empty(area);
            field.paint(&mut next, area, 12.0 + i as f32 / fps);
            changed += prev.diff(&next).len();
            prev = next;
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        println!("PAINT {ms:.2} ms/frame, {} of {} cells change per frame", changed / frames, area.area());
    }
}
