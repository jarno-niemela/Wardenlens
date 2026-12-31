//! The settings against ADR 0019 section 6.

use super::Sensitivity;
use super::settings::*;

/// Every spelling is read back as its own value, and nothing else is.
fn spellings<T: Setting + core::fmt::Debug>(name: &str, want: &[&str]) {
    assert_eq!(T::NAME, name);
    let got: Vec<&str> = T::ALL.iter().map(|v| v.as_str()).collect();
    assert_eq!(got, want);
    for (value, text) in T::ALL.iter().zip(want) {
        assert_eq!(T::from_name(text), Some(*value));
        for bad in [
            text.to_uppercase(),
            format!(" {text}"),
            format!("{text}\n"),
            format!("{text}\0"),
            text.get(1..).unwrap().to_owned(),
        ] {
            assert_eq!(T::from_name(&bad), None, "{bad:?}");
        }
    }
    for bad in [
        "",
        "none",
        "default",
        "0",
        "true",
        "motion_detect",
        "\u{fc}",
    ] {
        assert_eq!(T::from_name(bad), None, "{bad:?}");
    }
}

#[test]
fn every_value_has_the_one_spelling_of_the_adr() {
    spellings::<MotionDetect>("motion_detect", &["auto", "on", "off"]);
    spellings::<MotionMethod>(
        "motion_method",
        &["difference", "average", "mixture", "census", "flow"],
    );
    spellings::<Sensitivity>("motion_sensitivity", &["low", "medium", "high"]);
    spellings::<MotionDevice>("motion_device", &["auto", "cpu", "gpu"]);
}

#[test]
fn the_defaults_are_those_of_the_adr() {
    assert_eq!(
        MotionSettings::default().named(),
        [
            ("motion_detect", "auto"),
            ("motion_method", "average"),
            ("motion_sensitivity", "medium"),
            ("motion_device", "auto"),
        ]
    );
}

#[test]
fn detection_follows_the_setting_and_then_the_catalogue() {
    use CameraMotion as Camera;
    use Detection as D;
    let faults = [
        ChannelFault::NoPort,
        ChannelFault::NoChannelNumber,
        ChannelFault::NoPassword,
    ];
    let mut table = vec![
        (Camera::None, D::NoCameraEvents, true),
        (Camera::Reported, D::CameraReports, false),
    ];
    table.extend(faults.map(|f| (Camera::Unusable(f), D::ChannelUnusable(f), false)));
    for (camera, auto, is_on) in table {
        assert_eq!(MotionDetect::Auto.decide(camera), auto);
        assert_eq!(auto.is_on(), is_on, "{camera:?}");
        assert_eq!(MotionDetect::On.decide(camera), D::SetOn, "{camera:?}");
        assert_eq!(MotionDetect::Off.decide(camera), D::SetOff, "{camera:?}");
    }
    assert!(D::SetOn.is_on());
    assert!(!D::SetOff.is_on());
}

#[test]
fn what_is_not_built_falls_back_and_says_so() {
    for &method in MotionMethod::ALL {
        for &device in MotionDevice::ALL {
            let set = MotionSettings {
                method,
                device,
                ..MotionSettings::default()
            };
            let not_built = Some(Fallback::NotBuilt);
            let (built, method_fallback) = match method {
                MotionMethod::Difference => (BuiltMethod::Difference, None),
                MotionMethod::Average => (BuiltMethod::Average, None),
                MotionMethod::Census => (BuiltMethod::Census, None),
                _ => (BuiltMethod::Average, not_built),
            };
            let want = DetectorChoice {
                method: built,
                method_fallback,
                device: BuiltDevice::Cpu,
                device_fallback: not_built.filter(|_| device == MotionDevice::Gpu),
            };
            assert_eq!(set.detector(), want, "{set:?}");
        }
    }
}

#[test]
fn an_edit_changes_what_it_names_and_nothing_else() {
    let old = MotionSettings {
        detect: MotionDetect::On,
        method: MotionMethod::Census,
        sensitivity: Sensitivity::High,
        device: MotionDevice::Gpu,
    };
    assert_eq!(MotionSettingsEdit::default().apply(old), old);
    let edits = [
        MotionSettingsEdit {
            detect: Some(MotionDetect::Off),
            ..Default::default()
        },
        MotionSettingsEdit {
            method: Some(MotionMethod::Flow),
            ..Default::default()
        },
        MotionSettingsEdit {
            sensitivity: Some(Sensitivity::Low),
            ..Default::default()
        },
        MotionSettingsEdit {
            device: Some(MotionDevice::Cpu),
            ..Default::default()
        },
    ];
    let new = ["off", "flow", "low", "cpu"];
    for (i, (edit, new)) in edits.into_iter().zip(new).enumerate() {
        let mut want = old.named();
        want[i].1 = new;
        assert_eq!(edit.apply(old).named(), want);
    }
}
