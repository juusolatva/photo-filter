use super::*;
use crate::edit::Validate;
use std::io::{self, Read, Write};
use std::sync::Arc;

fn text(n: usize, f: impl Fn(usize, usize, usize) -> [f32; 3]) -> String {
    let mut out = format!("LUT_3D_SIZE {n}\n");
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let [x, y, z] = f(r, g, b);
                out.push_str(&format!("{x} {y} {z}\n"));
            }
        }
    }
    out
}
fn identity_text(n: usize) -> String {
    let s = (n - 1) as f32;
    text(n, |r, g, b| [r as f32 / s, g as f32 / s, b as f32 / s])
}
fn identity(n: usize) -> CubeLut {
    parse_cube(identity_text(n).as_bytes()).unwrap()
}
/// Deterministic values in [0, 1], f16-rounded by the parser.
fn noise(seed: usize) -> [f32; 3] {
    let mut x = (seed as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    std::array::from_fn(|_| {
        x ^= x >> 29;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        (x >> 40) as f32 / (1u64 << 24) as f32
    })
}
fn noisy(n: usize) -> CubeLut {
    parse_cube(text(n, |r, g, b| noise(r + n * (g + n * b))).as_bytes()).unwrap()
}
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

#[test]
fn lattice_points_are_exact() {
    let lut = noisy(5);
    for b in 0..5 {
        for g in 0..5 {
            for r in 0..5 {
                let t = [r as f32 / 4.0, g as f32 / 4.0, b as f32 / 4.0];
                assert_eq!(lut.tetra(t), lut.node([r, g, b]), "{r} {g} {b}");
            }
        }
    }
}

#[test]
fn identity_luts_reproduce_their_input() {
    let two = identity(2);
    let mut rng = Rng(7);
    for _ in 0..200 {
        let t = [rng.unit(), rng.unit(), rng.unit()];
        let out = two.tetra(t);
        assert!(
            (0..3).all(|c| (out[c] - t[c]).abs() < 1e-6),
            "{t:?} {out:?}"
        );
    }
    for n in [17, 33, 65] {
        let lut = identity(n);
        for _ in 0..200 {
            let t = [rng.unit(), rng.unit(), rng.unit()];
            let out = lut.tetra(t);
            assert!(
                (0..3).all(|c| (out[c] - t[c]).abs() < 5e-4),
                "{n} {t:?} {out:?}"
            );
        }
    }
}

#[test]
fn gray_axis_follows_the_diagonal_lerp() {
    let lut = noisy(9);
    for k in 0..=100 {
        let g = k as f32 / 100.0;
        let out = lut.tetra([g; 3]);
        let p = g * 8.0;
        let i = (p as usize).min(7);
        let f = p - i as f32;
        let (c0, c1) = (lut.node([i; 3]), lut.node([i + 1; 3]));
        for c in 0..3 {
            assert!((out[c] - (c0[c] + f * (c1[c] - c0[c]))).abs() < 1e-6, "{g}");
        }
    }
}

fn barycentric(lut: &CubeLut, t: [f32; 3]) -> [f64; 3] {
    let nm1 = (lut.size() - 1) as f64;
    let p = t.map(|v| f64::from(v) * nm1);
    let top = lut.size() - 2;
    let i: [usize; 3] = p.map(|v| (v as usize).min(top));
    let f: [f64; 3] = std::array::from_fn(|k| p[k] - i[k] as f64);
    let order = tetra_order(f.map(|v| v as f32));
    let mut corner = i;
    let mut weights = vec![(1.0 - f[order[0]], i)];
    for (step, axis) in order.iter().enumerate() {
        corner[*axis] += 1;
        let next = order.get(step + 1).map_or(0.0, |a| f[*a]);
        weights.push((f[*axis] - next, corner));
    }
    let mut out = [0.0; 3];
    for (w, c) in weights {
        for (k, v) in lut.node(c).iter().enumerate() {
            out[k] += w * f64::from(*v);
        }
    }
    out
}

#[test]
fn all_six_tetrahedra_match_a_barycentric_evaluation() {
    let lut = noisy(7);
    let mut rng = Rng(99);
    let mut seen = std::collections::HashSet::new();
    let mut points: Vec<[f32; 3]> = (0..3000)
        .map(|_| [rng.unit(), rng.unit(), rng.unit()])
        .collect();
    for _ in 0..500 {
        // Near and exactly on faces and the diagonal: ties and one-ulp neighbours.
        let (a, b) = (rng.unit(), rng.unit());
        points.push([a, a, b]);
        points.push([a, b, a]);
        points.push([b, a, a]);
        points.push([a, a, a]);
        points.push([a, a + 1e-6, a - 1e-6]);
    }
    for t in points {
        let t = t.map(|v| v.clamp(0.0, 1.0));
        let f = t.map(|v| (v * 6.0).fract());
        seen.insert(tetra_order(f));
        let (got, want) = (lut.tetra(t), barycentric(&lut, t));
        for c in 0..3 {
            assert!((f64::from(got[c]) - want[c]).abs() < 1e-5, "{t:?}");
        }
    }
    assert_eq!(seen.len(), 6, "{seen:?}");
}

#[test]
fn tie_breaking_matches_the_shader_order() {
    for (fraction, order) in [
        ([0.5, 0.5, 0.5], [0, 1, 2]),
        ([0.5, 0.5, 0.7], [2, 0, 1]),
        ([0.5, 0.3, 0.5], [0, 2, 1]),
        ([0.3, 0.5, 0.5], [1, 2, 0]),
        ([0.3, 0.5, 0.3], [1, 0, 2]),
        ([0.1, 0.2, 0.3], [2, 1, 0]),
    ] {
        assert_eq!(tetra_order(fraction), order, "{fraction:?}");
    }
}

#[test]
fn interpolation_is_continuous_across_cell_faces() {
    let lut = noisy(6);
    let mut rng = Rng(5);
    let delta = 1e-5_f32;
    for _ in 0..500 {
        let base = [rng.unit(), rng.unit(), rng.unit()];
        for axis in 0..3 {
            let k = (rng.next() % 4 + 1) as f32 / 5.0;
            let (mut lo, mut hi) = (base, base);
            lo[axis] = k - delta;
            hi[axis] = k + delta;
            let (a, b) = (lut.tetra(lo), lut.tetra(hi));
            assert!(
                (0..3).all(|c| (a[c] - b[c]).abs() < 1e-3),
                "{base:?} {axis}"
            );
        }
    }
}

#[test]
fn hash_equality_and_lattice_comparison() {
    let a = noisy(4);
    let b = noisy(4);
    assert_eq!(a.hash(), b.hash());
    assert_eq!(a, b);
    let titled = parse_cube(
        format!("TITLE x\n{}", text(4, |r, g, b| noise(r + 4 * (g + 4 * b)))).as_bytes(),
    )
    .unwrap();
    assert!(a.same_lattice(&titled));
    assert_ne!(a, titled);
    let other = identity(4);
    assert!(!a.same_lattice(&other));
    assert_ne!(a.hash(), other.hash());
    let shifted = format!(
        "DOMAIN_MAX 2 2 2\n{}",
        text(4, |r, g, b| noise(r + 4 * (g + 4 * b)))
    );
    assert!(!a.same_lattice(&parse_cube(shifted.as_bytes()).unwrap()));
    assert!(format!("{a:?}").len() < 100);
}

#[test]
fn new_validates_every_field() {
    let ok = vec![0_u16; 3 * 8];
    let unit = |size| LutHeader::unit(size, "");
    let domain = |min, max| LutHeader {
        size: 2,
        title: "",
        domain: LutDomain { min, max },
    };
    assert!(CubeLut::new(unit(2), ok.clone()).is_ok());
    let error = CubeLut::new(unit(1), ok.clone()).unwrap_err();
    assert_eq!(error, CubeError::Size(1));
    for (header, texels) in [
        (unit(2), vec![0; 5]),
        (domain([0.0; 3], [0.0; 3]), ok.clone()),
        (domain([f32::NAN; 3], [1.0; 3]), ok.clone()),
    ] {
        assert!(CubeLut::new(header, texels).is_err());
    }
    for bits in [0x7C00_u16, 0xFC00, 0x7E00, 0x4880, 0xC880] {
        let mut bad = ok.clone();
        bad[5] = bits;
        let error = CubeLut::new(unit(2), bad).unwrap_err();
        assert_eq!(error, CubeError::TexelValue, "{bits:#06x}");
    }
}

#[test]
fn slots_compare_intern_and_validate() {
    let a = LutSlot::Cube(Arc::new(noisy(3)));
    let same_content = LutSlot::Cube(Arc::new(noisy(3)));
    let titled_text = format!("TITLE x\n{}", text(3, |r, g, b| noise(r + 3 * (g + 3 * b))));
    let titled = LutSlot::Cube(Arc::new(parse_cube(titled_text.as_bytes()).unwrap()));
    for (left, right, equal) in [
        (&a, &a.clone(), true),
        (&a, &same_content, true),
        (&a, &LutSlot::None, false),
        (&LutSlot::None, &LutSlot::default(), true),
        (&a, &titled, false),
    ] {
        assert_eq!(left == right, equal, "{left:?} vs {right:?}");
    }
    let interned = same_content.clone().interned(&a);
    assert!(Arc::ptr_eq(interned.cube().unwrap(), a.cube().unwrap()));
    let kept = titled.clone().interned(&a);
    assert!(Arc::ptr_eq(kept.cube().unwrap(), titled.cube().unwrap()));
    assert!(LutSlot::None.interned(&a) == LutSlot::None);
    a.validate().unwrap();
    LutSlot::None.validate().unwrap();
    assert_eq!(LutSlot::None.estimated_bytes(), 0);
    assert!(a.estimated_bytes() >= 3 * 27 * 2);
}

#[path = "lut_tests/embed.rs"]
mod embed_tests;
#[path = "lut_tests/parse.rs"]
mod parse_tests;
