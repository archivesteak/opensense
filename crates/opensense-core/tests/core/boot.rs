//! C#'s BootTests: reading boot pictures, Acer's rules for them, the `\EFI\OEM` folder and the engine's startup
//! settings.

use std::sync::Arc;
use std::sync::Mutex;

use opensense_contract::boot::{
    BootLogoFormat, BootLogoImage, BootLogoProblem, BootLogoResult, BootLogoState, PixelSize, rules,
};
use opensense_contract::hardware::{AcerSmbios, AcerSmbiosRecord, GamingRecord};
use opensense_core::hardware::boot::{BootLogoFolder, BootLogoStore};

use crate::fakes::lock;
use crate::simulated::{SimulatedMachine, SimulatedModel};
use crate::support::pictures::{Jpeg, gif, gif_version, jpeg, jpeg_with};
use crate::support::{Started, TempDir};

fn read(data: &[u8]) -> Option<BootLogoImage> {
    BootLogoImage::read(data)
}

fn check(data: &[u8], screen: Option<PixelSize>) -> BootLogoProblem {
    rules::check(data, screen).0
}

const FULL_HD: PixelSize = PixelSize::new(1920, 1080);

#[test]
fn reads_a_gif_header() {
    for version in ["GIF87a", "GIF89a"] {
        assert_eq!(
            Some(BootLogoImage::new(BootLogoFormat::Gif, 640, 360, 8)),
            read(&gif_version(640, 360, version))
        );
    }
}

#[test]
fn reads_a_jpeg_frame_header_after_other_segments() {
    // Baseline, then progressive.
    for (frame, baseline) in [(0xC0, true), (0xC2, false)] {
        let expected = BootLogoImage {
            baseline,
            ..BootLogoImage::new(BootLogoFormat::Jpeg, 700, 400, 24)
        };
        assert_eq!(
            Some(expected),
            read(&jpeg_with(
                700,
                400,
                Jpeg {
                    frame,
                    ..Default::default()
                }
            ))
        );
    }
}

#[test]
fn jpegs_the_firmware_cant_decode() {
    let cases = [
        (
            "extended",
            jpeg_with(
                100,
                100,
                Jpeg {
                    frame: 0xC1,
                    ..Default::default()
                },
            ),
        ),
        (
            "arithmetic",
            jpeg_with(
                100,
                100,
                Jpeg {
                    frame: 0xC9,
                    ..Default::default()
                },
            ),
        ),
        (
            "12 bits",
            jpeg_with(
                100,
                100,
                Jpeg {
                    components: 1,
                    precision: 12,
                    ..Default::default()
                },
            ),
        ),
        (
            "sampled 3 times",
            jpeg_with(
                100,
                100,
                Jpeg {
                    sampling: 0x31,
                    ..Default::default()
                },
            ),
        ),
        (
            "sampled 4 times in each of three",
            jpeg_with(
                100,
                100,
                Jpeg {
                    sampling: 0x22,
                    ..Default::default()
                },
            ),
        ),
        (
            "16-bit quantization table",
            jpeg_with(
                100,
                100,
                Jpeg {
                    table: 0x10,
                    ..Default::default()
                },
            ),
        ),
        (
            "ids above 3, like Adobe's letters",
            jpeg_with(
                100,
                100,
                Jpeg {
                    scan_ids: b'R' - 1,
                    ..Default::default()
                },
            ),
        ),
        (
            "a picture after the end",
            jpeg_with(
                100,
                100,
                Jpeg {
                    after: jpeg(160, 120),
                    ..Default::default()
                },
            ),
        ),
    ];
    for (kind, data) in cases {
        assert!(!read(&data).unwrap().baseline, "{kind}");
        assert_eq!(BootLogoProblem::NotBaseline, check(&data, Some(FULL_HD)), "{kind}");
    }
}

#[test]
fn two_samples_per_block_and_restarts_are_fine() {
    assert!(
        read(&jpeg_with(
            100,
            100,
            Jpeg {
                sampling: 0x21,
                ..Default::default()
            }
        ))
        .unwrap()
        .baseline
    );
    assert!(
        read(&jpeg_with(
            100,
            100,
            Jpeg {
                components: 1,
                ..Default::default()
            }
        ))
        .unwrap()
        .baseline
    );
    // Zeros after the end don't matter: the firmware looks only for markers.
    assert!(
        read(&jpeg_with(
            100,
            100,
            Jpeg {
                after: vec![0; 16],
                ..Default::default()
            }
        ))
        .unwrap()
        .baseline
    );
}

#[test]
fn a_scan_of_one_component_of_three_is_not_decoded() {
    let mut data = jpeg(100, 100);
    let scan = data.iter().rposition(|b| *b == 0xDA).unwrap() - 1;
    data.splice(
        scan..scan + 4 + 1 + 2 * 3 + 3,
        [0xFF, 0xDA, 0x00, 8, 1, 1, 0x00, 0, 63, 0],
    );
    assert!(!read(&data).unwrap().baseline);
}

#[test]
fn cmyk_jpeg_is_32_bits_per_pixel() {
    assert_eq!(
        32,
        read(&jpeg_with(
            100,
            100,
            Jpeg {
                components: 4,
                ..Default::default()
            }
        ))
        .unwrap()
        .bits_per_pixel
    );
}

#[test]
fn huffman_table_segment_is_not_taken_for_a_frame_header() {
    let mut data = jpeg(100, 50);
    data.splice(2..2, [0xFF, 0xC4, 0x00, 0x04, 0x00, 0x00]); // DHT before the frame header
    assert_eq!(100, read(&data).unwrap().width);
}

#[test]
fn other_or_broken_files_are_not_read() {
    let cases: [&[u8]; 4] = [
        &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0, 0, 0], // PNG
        &[0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02],                               // scan before any frame header
        &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x40, 0x00],                         // segment longer than the file
        &[0x47, 0x49, 0x46],                                                 // "GIF", cut short
    ];
    for data in cases {
        assert_eq!(None, read(data), "{data:02X?}");
    }
}

#[test]
fn acer_rules() {
    assert_eq!(PixelSize::new(768, 432), rules::max_size(FULL_HD));

    assert_eq!(BootLogoProblem::None, check(&jpeg(768, 432), Some(FULL_HD)));
    assert_eq!(BootLogoProblem::TooManyPixels, check(&jpeg(769, 432), Some(FULL_HD)));
    assert_eq!(BootLogoProblem::TooManyPixels, check(&gif(768, 433), Some(FULL_HD)));
    assert_eq!(
        BootLogoProblem::ColorDepth,
        check(
            &jpeg_with(
                100,
                100,
                Jpeg {
                    components: 4,
                    ..Default::default()
                }
            ),
            Some(FULL_HD)
        )
    );
    assert_eq!(BootLogoProblem::NotGifOrJpeg, check(&[1, 2, 3], Some(FULL_HD)));
    // The size isn't checked while the screen is unknown.
    assert_eq!(BootLogoProblem::None, check(&jpeg(4000, 3000), None));
}

#[test]
fn files_over_35_mb_are_refused() {
    let mut data = vec![0u8; rules::MAX_BYTES + 1];
    let picture = gif(100, 100);
    data[..picture.len()].copy_from_slice(&picture);
    assert_eq!(BootLogoProblem::FileTooLarge, check(&data, Some(FULL_HD)));
}

fn files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn a_new_picture_replaces_the_old_one_whatever_its_format() {
    let root = TempDir::new();
    let folder = BootLogoFolder::new(root.path(), Box::new(|| None));
    let gif = gif(100, 100);
    assert_eq!(BootLogoResult::Done, folder.write(&read(&gif).unwrap(), &gif));
    assert_eq!(BootLogoFormat::Gif, folder.read().unwrap().unwrap().0);

    let jpeg = jpeg(200, 100);
    assert_eq!(BootLogoResult::Done, folder.write(&read(&jpeg).unwrap(), &jpeg));

    assert_eq!(vec!["AcerLogo.jpg"], files(&folder.folder));
    assert_eq!(Some(jpeg), folder.read().unwrap().unwrap().1);
}

#[test]
fn not_enough_space_leaves_the_old_logo() {
    let root = TempDir::new();
    let free = Arc::new(Mutex::new(Some(u64::MAX)));
    let reading = free.clone();
    let folder = BootLogoFolder::new(root.path(), Box::new(move || *lock(&reading)));
    let gif = gif(100, 100);
    folder.write(&read(&gif).unwrap(), &gif);

    *lock(&free) = Some(1000);
    let jpeg = jpeg(200, 100);
    assert_eq!(BootLogoResult::NoSpace, folder.write(&read(&jpeg).unwrap(), &jpeg));
    assert_eq!(vec!["AcerLogo.gif"], files(&folder.folder));
}

#[test]
fn restoring_removes_the_picture() {
    let root = TempDir::new();
    let folder = BootLogoFolder::new(root.path(), Box::new(|| None));
    let gif = gif(100, 100);
    folder.write(&read(&gif).unwrap(), &gif);

    assert!(folder.restore());
    assert_eq!(None, folder.read().unwrap());
    assert!(folder.restore()); // nothing left to remove
}

fn custom_logo_smbios() -> AcerSmbios {
    AcerSmbios::new(
        Some(2),
        Some(0x53),
        vec![AcerSmbiosRecord::new(GamingRecord::CustomBootLogo as u8, 1)],
        Vec::new(),
    )
}

/// A Nitro whose EFI system partition is a folder in `dir`.
fn with_esp(dir: &TempDir, setup: impl FnOnce(&mut SimulatedMachine)) -> SimulatedMachine {
    let mut machine = SimulatedMachine::new(SimulatedModel::Nitro2021);
    machine.system_partition = Some(dir.join("esp"));
    setup(&mut machine);
    machine
}

#[test]
fn boot_animation_is_read_and_written_in_the_firmware() {
    let s = Started::new(SimulatedMachine::new(SimulatedModel::Nitro2021));
    let snapshot = s.service().get_snapshot().unwrap();
    assert!(snapshot.capabilities.boot_animation);
    assert_eq!(Some(true), snapshot.firmware.unwrap().boot_animation);

    assert!(s.service().set_boot_animation(false).unwrap());
    assert_eq!(
        Some(false),
        s.service().get_snapshot().unwrap().firmware.unwrap().boot_animation
    );
}

#[test]
fn no_custom_logo_without_the_firmware_record_or_the_setup_switch() {
    let dir = TempDir::new();
    let s = Started::new_in(with_esp(&dir, |m| m.custom_boot_logo_switch = false), dir);

    let caps = s.service().get_snapshot().unwrap().capabilities;
    assert!(!caps.custom_boot_logo);
    assert!(!caps.custom_boot_logo_switch);
    assert_eq!(
        BootLogoResult::Unsupported,
        s.service().set_boot_logo(&gif(100, 100)).unwrap()
    );
}

#[test]
fn the_setup_switch_alone_offers_the_custom_logo_and_is_turned_on_with_one() {
    // The AN515-57: SMBIOS says no custom logo, but its BIOS setup has "Customize POST animation" (misc setting 8).
    let dir = TempDir::new();
    let s = Started::new_in(with_esp(&dir, |m| m.custom_boot_logo_shown = false), dir);
    let caps = s.service().get_snapshot().unwrap().capabilities;
    assert!(caps.custom_boot_logo_switch);
    assert!(caps.custom_boot_logo);
    assert!(!s.machine.laptop().custom_boot_logo_shown());

    assert_eq!(BootLogoResult::Done, s.service().set_boot_logo(&gif(100, 100)).unwrap());
    assert!(s.machine.laptop().custom_boot_logo_shown());
}

#[test]
fn a_jpeg_the_firmware_cant_decode_is_refused() {
    let dir = TempDir::new();
    let s = Started::new_in(with_esp(&dir, |m| m.smbios = custom_logo_smbios()), dir);

    let progressive = jpeg_with(
        700,
        400,
        Jpeg {
            frame: 0xC2,
            ..Default::default()
        },
    );
    assert_eq!(
        BootLogoResult::NotBaseline,
        s.service().set_boot_logo(&progressive).unwrap()
    );
    assert!(!s.service().get_boot_logo().unwrap().custom);
}

#[test]
fn no_custom_logo_without_an_efi_system_partition() {
    let mut machine = SimulatedMachine::new(SimulatedModel::Nitro2021);
    machine.smbios = custom_logo_smbios();
    let s = Started::new(machine);

    assert!(!s.service().get_snapshot().unwrap().capabilities.custom_boot_logo);
}

#[test]
fn a_custom_logo_is_checked_written_and_removed() {
    let dir = TempDir::new();
    let esp = dir.join("esp");
    let s = Started::new_in(with_esp(&dir, |m| m.smbios = custom_logo_smbios()), dir);
    assert!(s.service().get_snapshot().unwrap().capabilities.custom_boot_logo);
    assert_eq!(
        BootLogoState {
            custom: false,
            format: None,
            image: None,
            screen: Some(FULL_HD)
        },
        s.service().get_boot_logo().unwrap()
    );

    assert_eq!(
        BootLogoResult::TooManyPixels,
        s.service().set_boot_logo(&jpeg(800, 400)).unwrap()
    );
    assert_eq!(
        BootLogoResult::NotGifOrJpeg,
        s.service().set_boot_logo(&[0x42, 0x4D, 0, 0]).unwrap()
    ); // a BMP

    let logo = jpeg(700, 400);
    assert_eq!(BootLogoResult::Done, s.service().set_boot_logo(&logo).unwrap());
    assert!(esp.join("EFI").join("OEM").join("AcerLogo.jpg").exists());
    let state = s.service().get_boot_logo().unwrap();
    assert!(state.custom);
    assert_eq!(Some(BootLogoFormat::Jpeg), state.format);
    assert_eq!(Some(logo), state.image);

    assert!(s.service().restore_boot_logo().unwrap());
    assert!(!s.service().get_boot_logo().unwrap().custom);
}

#[test]
fn the_size_must_be_checkable() {
    let dir = TempDir::new();
    let s = Started::new_in(with_esp(&dir, |m| m.smbios = custom_logo_smbios()), dir);
    *lock(&s.machine.screen) = None; // e.g. the lid is closed

    assert_eq!(
        BootLogoResult::ScreenUnknown,
        s.service().set_boot_logo(&gif(100, 100)).unwrap()
    );
}
