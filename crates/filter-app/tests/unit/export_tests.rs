use super::{
    AtomicBool, AtomicU64, BasicAdjustments, ExportFormat, ExportResize, ExportWork, Ordering,
    Progress, TilePlan, export_image,
};
use filter_io::{
    BitDepth, CancelWriter, JpegOptions, PngOptions, ResizeBands, TiffOptions, WebPOptions,
    publish as publish_export,
};
use std::io::{Seek, Write};
use std::time::Instant;

#[test]
fn export_requires_an_extension_matching_the_selected_format() {
    assert!(
        ExportFormat::Png(PngOptions::default())
            .validate_path(std::path::Path::new("photo.png"))
            .is_ok()
    );
    assert!(
        ExportFormat::Png(PngOptions::default())
            .validate_path(std::path::Path::new("photo.PNG"))
            .is_ok()
    );
    assert!(
        ExportFormat::Png(PngOptions::default())
            .validate_path(std::path::Path::new("photo.jpg"))
            .is_err()
    );
    assert!(
        ExportFormat::Png(PngOptions::default())
            .validate_path(std::path::Path::new("photo"))
            .is_err()
    );
}

#[test]
fn jpeg_accepts_both_extensions_case_insensitively() {
    let format = ExportFormat::Jpeg(JpegOptions::default());
    for path in ["photo.jpg", "photo.JPEG", "photo.JPG", "photo.jpeg"] {
        assert!(format.validate_path(std::path::Path::new(path)).is_ok());
    }
    for path in ["photo.png", "photo", "photo.webp"] {
        assert!(format.validate_path(std::path::Path::new(path)).is_err());
    }
}

#[test]
fn webp_requires_its_extension_case_insensitively() {
    let format = ExportFormat::WebP(WebPOptions::default());
    assert_eq!(format.extension(), "webp");
    assert_eq!(format.label(), "Lossless WebP");
    for path in ["photo.webp", "photo.WEBP"] {
        assert!(format.validate_path(std::path::Path::new(path)).is_ok());
    }
    for path in ["photo.png", "photo.jpg", "photo"] {
        assert!(format.validate_path(std::path::Path::new(path)).is_err());
    }
}

#[test]
fn tiff_accepts_both_extensions_case_insensitively() {
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        let format = ExportFormat::Tiff(TiffOptions {
            bit_depth,
            ..Default::default()
        });
        assert_eq!(format.extension(), "tiff");
        assert!(format.label().contains("TIFF"));
        for path in ["photo.tif", "photo.TIFF", "photo.TIF", "photo.tiff"] {
            assert!(format.validate_path(std::path::Path::new(path)).is_ok());
        }
        for path in ["photo.png", "photo.jpg", "photo.webp", "photo"] {
            assert!(format.validate_path(std::path::Path::new(path)).is_err());
        }
    }
}

#[test]
fn cancellation_during_encoding_preserves_destination() {
    struct CancelAfterWrite<'a> {
        file: &'a mut std::fs::File,
        cancel: &'a AtomicBool,
    }
    impl Write for CancelAfterWrite<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let written = self.file.write(bytes)?;
            self.cancel.store(true, Ordering::Relaxed);
            Ok(written)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }
    impl Seek for CancelAfterWrite<'_> {
        fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
            self.file.seek(position)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    for format in [
        ExportFormat::Png(PngOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        }),
        ExportFormat::Png(PngOptions::default()),
        ExportFormat::Jpeg(JpegOptions::default()),
        ExportFormat::WebP(WebPOptions::default()),
        ExportFormat::Tiff(TiffOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        }),
        ExportFormat::Tiff(TiffOptions::default()),
    ] {
        let path = directory
            .path()
            .join(format!("edited.{}", format.extension()));
        std::fs::write(&path, b"original").unwrap();
        let cancel = AtomicBool::new(false);
        let result = publish_export(&path, &cancel, |file| {
            let output = CancelWriter::new(
                CancelAfterWrite {
                    file,
                    cancel: &cancel,
                },
                &cancel,
            );
            let bands = [Ok(vec![[half::f16::ONE; 4]; 17 * 9])];
            match format {
                ExportFormat::Png(options) => {
                    filter_io::write_srgb_png(output, 17, 9, None, options, bands)
                }
                ExportFormat::Jpeg(options) => {
                    filter_io::write_srgb8_jpeg(output, 17, 9, None, options, bands)
                }
                ExportFormat::WebP(options) => {
                    filter_io::write_srgb8_webp(output, 17, 9, None, options, bands)
                }
                ExportFormat::Tiff(options) => {
                    filter_io::write_srgb_tiff(output, 17, 9, options, bands)
                }
            }
        });
        // The writer's Cancelled survives each encoder's own error type.
        let error = result.unwrap_err();
        assert!(
            filter_io::is_cancelled(&error),
            "{format:?}: {:?}",
            error.chain().map(|e| format!("{e:?}")).collect::<Vec<_>>()
        );
        assert!(cancel.load(Ordering::Relaxed));
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 4);
}

#[test]
fn tiff_stream_failures_and_conversion_cancellation_preserve_destination() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("edited.tiff");
    for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
        for failure in 0..4 {
            std::fs::write(&path, b"original").unwrap();
            let cancel = AtomicBool::new(false);
            let result = publish_export(&path, &cancel, |file| {
                let bands = match failure {
                    0 => vec![
                        Ok(vec![[half::f16::ONE; 4]; 256 * 64]),
                        Err(anyhow::anyhow!("producer failed")),
                    ],
                    1 => vec![Ok(vec![[half::f16::ONE; 4]; 17])],
                    2 => vec![Ok(vec![[half::f16::ONE; 4]; 256 * 64 + 1])],
                    _ => vec![Ok(vec![[half::f16::ONE; 4]; 256 * 64])],
                };
                let mut checks = 0;
                filter_io::write_srgb_tiff_cancellable(
                    file,
                    256,
                    64,
                    TiffOptions {
                        bit_depth,
                        ..Default::default()
                    },
                    bands,
                    || {
                        checks += 1;
                        failure == 3 && checks >= 4
                    },
                )
            });
            assert!(result.is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"original");
            assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        }
    }
}

#[test]
#[cfg(unix)]
fn export_uses_creation_defaults_and_preserves_existing_unix_mode() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let reference = directory.path().join("normal-file");
    std::fs::write(&reference, b"normal creation").unwrap();
    let path = directory.path().join("edited.png");
    let cancel = AtomicBool::new(false);
    publish_export(&path, &cancel, |file| {
        file.write_all(b"new")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        std::fs::metadata(reference).unwrap().permissions().mode() & 0o777
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
    publish_export(&path, &cancel, |file| {
        file.write_all(b"replacement")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o640
    );
}

#[test]
#[cfg(unix)]
fn export_through_a_link_updates_its_target_and_rejects_broken_links() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target.png");
    std::fs::write(&target, b"old").unwrap();
    let link = directory.path().join("link.png");
    symlink("target.png", &link).unwrap();
    let cancel = AtomicBool::new(false);
    publish_export(&link, &cancel, |file| {
        file.write_all(b"new")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("target.png")
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    let broken = directory.path().join("broken.png");
    symlink("missing.png", &broken).unwrap();
    assert!(
        publish_export(&broken, &cancel, |file| {
            file.write_all(b"new")?;
            Ok(())
        })
        .is_err()
    );
    assert!(
        std::fs::symlink_metadata(&broken)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!directory.path().join("missing.png").exists());
}

#[test]
fn failed_or_cancelled_export_preserves_destination_and_cleans_temp_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("edited.png");
    std::fs::write(&path, b"original").unwrap();
    let cancel = AtomicBool::new(false);
    let result = publish_export(&path, &cancel, |file| {
        file.write_all(b"incomplete")?;
        anyhow::bail!("simulated encode failure");
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    let result = publish_export(&path, &cancel, |file| {
        filter_io::write_srgb_png(
            file,
            1,
            1,
            Some(&[0; 7]),
            filter_io::PngOptions::default(),
            [Ok(vec![[half::f16::ONE; 4]])],
        )
    });
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Invalid source EXIF metadata")
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    let result = publish_export(&path, &cancel, |file| {
        file.write_all(b"finished but cancelled")?;
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    cancel.store(false, Ordering::Relaxed);
    publish_export(&path, &cancel, |file| {
        file.write_all(b"complete")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"complete");
}

#[test]
fn resize_failures_and_cancellation_preserve_destinations_in_every_format() {
    let directory = tempfile::tempdir().unwrap();
    for format in [
        ExportFormat::Png(PngOptions::default()),
        ExportFormat::Png(PngOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        }),
        ExportFormat::Jpeg(JpegOptions::default()),
        ExportFormat::WebP(WebPOptions::default()),
        ExportFormat::Tiff(TiffOptions::default()),
        ExportFormat::Tiff(TiffOptions {
            bit_depth: BitDepth::Eight,
            ..Default::default()
        }),
    ] {
        for failure in 0..7 {
            let path = directory
                .path()
                .join(format!("resized.{}", format.extension()));
            std::fs::write(&path, b"original").unwrap();
            let cancel = AtomicBool::new(false);
            let mut index = 0;
            let bands = std::iter::from_fn(|| {
                index += 1;
                match index {
                    1 if failure == 5 => Some(Ok(Vec::new())),
                    1 => Some(Ok(vec![[half::f16::ONE; 4]; 8])),
                    2 if failure == 0 => Some(Err(anyhow::anyhow!("render failed"))),
                    2 if failure == 1 => None,
                    2 if failure == 2 => {
                        cancel.store(true, Ordering::Relaxed);
                        Some(Ok(vec![[half::f16::ONE; 4]; 8]))
                    }
                    2 if failure == 4 => Some(Ok(Vec::new())),
                    2 => Some(Ok(vec![[half::f16::ONE; 4]; 8])),
                    3 if failure == 3 => Some(Err(anyhow::anyhow!("late render failure"))),
                    3 if failure == 6 => Some(Ok(Vec::new())),
                    _ => None,
                }
            });
            let result = publish_export(&path, &cancel, |file| {
                let bands = ResizeBands::new(bands, (4, 4), (2, 2), &cancel)?;
                match format {
                    ExportFormat::Png(options) => {
                        filter_io::write_srgb_png(file, 2, 2, None, options, bands)
                    }
                    ExportFormat::Jpeg(options) => {
                        filter_io::write_srgb8_jpeg(file, 2, 2, None, options, bands)
                    }
                    ExportFormat::WebP(options) => {
                        filter_io::write_srgb8_webp(file, 2, 2, None, options, bands)
                    }
                    ExportFormat::Tiff(options) => {
                        filter_io::write_srgb_tiff(file, 2, 2, options, bands)
                    }
                }
            });
            assert!(result.is_err(), "{format:?}, failure {failure}");
            assert_eq!(std::fs::read(&path).unwrap(), b"original");
        }
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 4);
}

#[path = "export_tests/render.rs"]
mod render;
