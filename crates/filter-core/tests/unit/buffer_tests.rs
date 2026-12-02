use super::{ImageBuffer, f16};
#[test]
fn validates_shape() {
    assert!(ImageBuffer::new(0, 1, vec![]).is_err());
    assert!(ImageBuffer::new(2, 1, vec![[f16::ZERO; 4]]).is_err());
}
#[test]
fn proxy_is_linear_and_alpha_weighted() {
    let image = ImageBuffer::new(2, 1, vec![[f16::ONE; 4], [f16::ZERO; 4]]).unwrap();
    let p = image.proxy(1).pixels[0].map(f16::to_f32);
    assert_eq!(p, [1.0, 1.0, 1.0, 0.5]);
}
#[test]
fn proxy_retains_thin_images() {
    let image = ImageBuffer::new(1, 100, vec![[f16::ONE; 4]; 100]).unwrap();
    assert_eq!((image.proxy(2).width(), image.proxy(2).height()), (1, 2));
}

#[test]
fn proxy_ignores_hidden_and_non_finite_values_and_clamps_alpha() {
    let px = |r: f32, a: f32| {
        [
            f16::from_f32(r),
            f16::from_f32(0.5),
            f16::from_f32(0.5),
            f16::from_f32(a),
        ]
    };
    // Transparent NaN/Inf color, non-finite alpha and over-unity alpha beside a visible pixel.
    let image = ImageBuffer::new(
        4,
        1,
        vec![
            px(f32::NAN, 0.0),
            px(f32::INFINITY, 0.0),
            px(0.25, f32::NAN),
            px(0.75, 2.0),
        ],
    )
    .unwrap();
    let p = image.proxy(1).pixels()[0].map(f16::to_f32);
    assert!(p.iter().all(|v| v.is_finite()), "{p:?}");
    assert_eq!(p[0], 0.75, "only the visible pixel contributes color");
    assert_eq!(p[3], 0.25, "alpha: one clamped-opaque pixel of four");
}

#[test]
fn proxy_matches_a_serial_reference_exactly() {
    let (w, h) = (97_u32, 61_u32);
    let pixels = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / w as f32;
            let y = (i / w) as f32 / h as f32;
            [x, y, x * y * 3.0 - 0.5, [0.0, 0.3, 1.0][i as usize % 3]].map(f16::from_f32)
        })
        .collect();
    let image = ImageBuffer::new(w, h, pixels).unwrap();
    let a = image.proxy(23);
    // Rerunning on another rayon pool size gives the same bits.
    let b = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .build()
        .unwrap()
        .install(|| image.proxy(23));
    assert_eq!(a.pixels(), b.pixels());
    assert_eq!((a.width(), a.height()), (23, 14));
}
