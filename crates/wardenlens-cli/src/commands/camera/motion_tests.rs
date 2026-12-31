//! `camera motion` (#848): what it shows, changes, refuses and logs.

use wardenlens_core::motion::{
    MotionDetect, MotionDevice, MotionMethod, MotionSettings, Sensitivity, Setting,
};

use super::motion::motion;
use super::tests::{Site, add_closed, args, closed_port, foreign, pw, run_add};
use super::*;
use crate::args::{AddArgs, CameraMotionArgs, Cli, Command};
use crate::terminal::testing::Scripted;
use crate::test_support::ThreadLog;
use clap::{CommandFactory as _, Parser as _};

const CHANGED: &str = "a motion setting was changed";

/// The arguments as they are typed.
fn parse(args: &[&str]) -> CameraMotionArgs {
    let line = ["wardenlens", "camera", "motion"].iter().chain(args);
    match Cli::try_parse_from(line).unwrap().command {
        Some(Command::Camera(CameraCommand::Motion(a))) => a,
        other => panic!("{other:?}"),
    }
}

fn run(site: &Site, args: &[&str]) -> Result<(String, String), CameraCmdError> {
    let mut term = Scripted::piped("");
    motion(&site.config, &parse(args), &mut term)?;
    let text = |bytes| String::from_utf8(bytes).unwrap();
    Ok((text(term.out), text(term.err)))
}

fn stored(site: &Site, id: &str) -> MotionSettings {
    let index = Index::open(site.config.database_path()).unwrap();
    let stored = index.motion_settings(&CameraId::new(id).unwrap());
    let stored = stored.unwrap().unwrap();
    assert_eq!(stored.unknown, [""; 0]);
    stored.settings
}

fn site() -> Site {
    let site = Site::new();
    let yard = AddArgs {
        name: Some("sentinel name".to_owned()),
        ..args("yard", "127.0.0.1", "rtt/rtt-8700", Some(closed_port()))
    };
    let added = run_add(&site, &foreign(), &yard, &pw());
    added.result.unwrap();
    add_closed(&site, "lawn", "reolink/rlc-520a");
    site
}

#[test]
fn without_options_it_shows_the_settings_and_changes_and_logs_nothing() {
    let site = site();
    let log = ThreadLog::start();
    let (out, err) = run(&site, &["yard"]).unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "yard");
    assert!(lines[1].starts_with("  detect       auto (on for this camera: "));
    assert_eq!(lines[2], "  method       average");
    assert_eq!(lines[3], "  sensitivity  medium");
    assert_eq!(lines[4], "  device       auto");
    assert_eq!(lines.len(), 5);
    assert!(err.contains("does not detect motion itself yet"), "{err}");
    let (out, _) = run(&site, &["lawn"]).unwrap();
    assert!(out.contains("auto (off for this camera: it reports motion itself)"));
    assert_eq!(log.matching(&[CHANGED]), [""; 0]);
    assert_eq!(stored(&site, "yard"), MotionSettings::default());
}

/// The line of `detect`.
fn detect(site: &Site, args: &[&str]) -> String {
    let (out, err) = run(site, args).unwrap();
    for word in ["credential", "cam:", "sentinel"] {
        assert!(!out.contains(word) && !err.contains(word), "{out}{err}");
    }
    out.lines()
        .find(|l| l.starts_with("  detect "))
        .unwrap()
        .to_owned()
}

fn drop_login(site: &Site, id: &str) {
    let key = KeyFile::load(site.config.key_file()).unwrap();
    let mut vault = Vault::open(&vault_path(&site.config), key).unwrap();
    let id = CameraId::new(id).unwrap();
    assert!(
        vault
            .rm(&id.entry_id(EntryKind::Credential).unwrap())
            .unwrap()
    );
}

/// `auto` says that a camera reports motion only if its login is there (reolink: a vendor channel
/// with a port, tp-link: ONVIF, rtt: nothing listed).
#[test]
fn auto_claims_only_what_the_catalogue_and_the_vault_say() {
    const REPORTS: &str = "(off for this camera: it reports motion itself)";
    let site = site();
    add_closed(&site, "gate", "tp-link/tapo-c110");
    let none = detect(&site, &["yard"]);
    assert!(none.contains("(on for this camera: "), "{none}");
    for id in ["lawn", "gate"] {
        assert!(detect(&site, &[id]).ends_with(REPORTS));
        drop_login(&site, id);
    }
    drop_login(&site, "yard");
    let vendor = "but no password is stored for it)";
    let onvif = "no password is stored, and not every camera sends them without one)";
    for (id, want) in [("lawn", vendor), ("gate", onvif)] {
        let line = detect(&site, &[id]);
        assert!(
            line.contains("auto (off ") && line.ends_with(want),
            "{line}"
        );
    }
    assert_eq!(detect(&site, &["yard"]), none);

    // The setting decides, not the camera.
    assert_eq!(
        detect(&site, &["lawn", "--detect", "on"]),
        "  detect       on"
    );
    assert_eq!(
        detect(&site, &["lawn", "--detect", "off"]),
        "  detect       off"
    );
}

/// Changes a byte of the sealed login of `id` in the vault file. The id is in the file twice, before
/// the login and in an index, so the place is the one that leaves a vault that opens.
fn damage_login(site: &Site, id: &str) {
    let path = vault_path(&site.config);
    let entry = CameraId::new(id).unwrap();
    let entry = entry.entry_id(EntryKind::Credential).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let text = entry.as_str().as_bytes();
    let found = (0..bytes.len()).filter(|i| bytes[*i..].starts_with(text));
    let is_damaged = found.into_iter().any(|at| {
        let mut changed = bytes.clone();
        changed[at..][text.len()..][30] ^= 1;
        std::fs::write(&path, changed).unwrap();
        let key = KeyFile::load(site.config.key_file()).unwrap();
        let got = Vault::open(&path, key).map(|v| v.get(&entry));
        matches!(got, Ok(Err(VaultError::CorruptEntry { .. })))
    });
    assert!(is_damaged);
}

/// No key, no vault, or an entry that cannot be read: settings are shown and changed all the same.
#[test]
fn without_a_usable_vault_the_password_is_said_to_be_unchecked() {
    for broken in ["key", "vault", "entry"] {
        let site = site();
        match broken {
            "key" => std::fs::remove_file(site.config.key_file()).unwrap(),
            "vault" => std::fs::remove_file(vault_path(&site.config)).unwrap(),
            _ => damage_login(&site, "lawn"),
        }
        let files = site.files();
        for args in [&["lawn"][..], &["lawn", "--sensitivity", "low"]] {
            let line = detect(&site, args);
            assert!(
                line.ends_with("whether a password is stored was not checked)"),
                "{broken}: {line}"
            );
        }
        assert_eq!(stored(&site, "lawn").sensitivity, Sensitivity::Low);
        assert_eq!(site.files(), files, "{broken}: nothing is created");
    }
}

#[test]
fn options_change_what_they_name_and_every_change_is_logged_once() {
    let site = site();
    let log = ThreadLog::start();
    let (out, _) = run(&site, &["yard", "--method", "mixture", "--device", "gpu"]).unwrap();
    assert!(out.contains("method       mixture (not in this version yet: average is used"));
    assert!(out.contains("device       gpu (not in this version yet: cpu is used"));
    assert!(!out.contains("nothing to change"), "{out}");
    let want = MotionSettings {
        method: MotionMethod::Mixture,
        device: MotionDevice::Gpu,
        ..MotionSettings::default()
    };
    assert_eq!(stored(&site, "yard"), want);
    assert_eq!(stored(&site, "lawn"), MotionSettings::default());
    assert_eq!(log.matching(&[CHANGED]).len(), 2);
    let of = ["by=\"cli\" ", "camera=yard ", CHANGED];
    for parts in [
        [
            "setting=\"motion_method\" ",
            "old=\"average\" ",
            "new=\"mixture\" ",
        ],
        [
            "setting=\"motion_device\" ",
            "old=\"auto\" ",
            "new=\"gpu\" ",
        ],
    ] {
        let needles = [of.as_slice(), parts.as_slice()].concat();
        assert_eq!(log.matching(&needles).len(), 1, "{}", log.text());
    }

    // The same again changes nothing, so nothing is logged.
    let (out, _) = run(&site, &["yard", "--method", "mixture"]).unwrap();
    assert!(out.starts_with("yard: nothing to change\nyard\n"), "{out}");
    assert_eq!(log.matching(&[CHANGED]).len(), 2);

    let (out, _) = run(&site, &["yard", "--detect", "off", "--sensitivity", "high"]).unwrap();
    assert!(out.contains("  detect       off\n"), "{out}");
    let want = MotionSettings {
        detect: MotionDetect::Off,
        sensitivity: Sensitivity::High,
        ..want
    };
    assert_eq!(stored(&site, "yard"), want);
    assert_eq!(log.matching(&[CHANGED]).len(), 4);

    // The address and the display name of the camera are not in the log.
    for secret in ["127.0.0.1", "sentinel"] {
        assert!(!log.text().contains(secret), "{}", log.text());
    }
}

fn values<T: Setting>() -> Vec<&'static str> {
    T::ALL.iter().map(|v| v.as_str()).collect()
}

fn options() -> [(&'static str, Vec<&'static str>); 4] {
    [
        ("--detect", values::<MotionDetect>()),
        ("--method", values::<MotionMethod>()),
        ("--sensitivity", values::<Sensitivity>()),
        ("--device", values::<MotionDevice>()),
    ]
}

/// Only a choice that this version does not have gets a remark.
#[test]
fn a_remark_names_what_is_used_instead_of_what_is_not_built() {
    let site = site();
    for method in values::<MotionMethod>() {
        let (out, _) = run(&site, &["yard", "--method", method]).unwrap();
        let remark = match method {
            "difference" | "average" | "census" => "",
            _ => " (not in this version yet: average is used until an update brings it)",
        };
        let line = format!("  method       {method}{remark}");
        assert!(out.lines().any(|l| l == line), "{line}: {out}");
    }
}

/// Shown with every choice that ends in such a method, whether it is made or only looked at.
#[test]
fn the_weakness_of_a_method_is_told_whenever_it_is_in_use() {
    let site = site();
    let told = |args: &[&str]| {
        let (out, err) = run(&site, args).unwrap();
        assert!(!out.contains("can miss"), "{out}");
        let lines = err.lines().filter(|l| l.contains("can miss"));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    for method in values::<MotionMethod>() {
        let parts: &[&str] = match method {
            "difference" => &["slow movement", "towards or away from the camera"],
            "census" => &["noise at night", "hardly stands out"],
            _ => &[],
        };
        for args in [&["yard", "--method", method][..], &["yard"]] {
            let lines = told(args);
            assert_eq!(lines.len(), usize::from(!parts.is_empty()), "{args:?}");
            for line in lines {
                assert!(line.starts_with(&format!("note: the method {method} ")));
                for part in parts.iter().chain(&["average"]) {
                    assert!(line.contains(part), "{part}: {line}");
                }
            }
        }
    }
    let mut cli = Cli::command();
    let motion = cli.find_subcommand_mut("camera").unwrap();
    let motion = motion.find_subcommand_mut("motion").unwrap();
    let help = motion.render_long_help().to_string();
    for part in [
        "`difference` can miss slow movement",
        "noise at night",
        "hardly stands out",
    ] {
        assert!(help.contains(part), "{part}: {help}");
    }
}

#[test]
fn an_unknown_value_lists_the_valid_ones_and_changes_nothing() {
    let site = site();
    let log = ThreadLog::start();
    for (option, valid) in options() {
        for bad in ["sentinel", "", "AUTO", " low"] {
            // The other options are fine, and are not applied either.
            let mut line = vec!["yard", option, bad];
            for (other, values) in options() {
                if other != option {
                    line.extend([other, values[2]]);
                }
            }
            let err = run(&site, &line).unwrap_err();
            let text = err.to_string();
            assert!(
                text.contains(option) && text.contains(&valid.join(", ")),
                "{text}"
            );
            assert!(!text.contains("sentinel"), "{text}");
            assert_eq!(err.exit_code(), 1);
        }
    }
    assert_eq!(stored(&site, "yard"), MotionSettings::default());
    assert_eq!(log.matching(&[CHANGED]), [""; 0]);
}

#[test]
fn every_value_is_accepted_and_in_the_help() {
    let site = site();
    let mut cli = Cli::command();
    let motion = cli.find_subcommand_mut("camera").unwrap();
    let motion = motion.find_subcommand_mut("motion").unwrap();
    let help = motion.render_long_help().to_string();
    for (option, valid) in options() {
        assert!(
            help.contains(&format!("{option} <{}>", valid.join("|"))),
            "{help}"
        );
        for value in valid {
            let (out, _) = run(&site, &["yard", option, value]).unwrap();
            let name = option.trim_start_matches('-');
            let line = format!("  {name:<11}  {value}");
            assert!(out.contains(&line), "{line}: {out}");
        }
    }
}

/// The CHECKs of the schema refuse such a value, so the test changes a letter in the file.
#[test]
fn an_unknown_stored_value_is_a_warning_and_the_next_change_repairs_it() {
    let site = Site::new();
    add_closed(&site, "yard", "reolink/rlc-520a");
    let path = site.config.database_path();
    let mut bytes = std::fs::read(path).unwrap();
    let row = b"autoaveragemediumauto";
    let at: Vec<usize> = (0..bytes.len())
        .filter(|i| bytes[*i..].starts_with(row))
        .collect();
    assert_eq!(at.len(), 1);
    bytes[at[0] + 4] = b'A';
    std::fs::write(path, bytes).unwrap();

    let (out, err) = run(&site, &["yard"]).unwrap();
    assert!(out.contains("  method       average\n"), "{out}");
    let warnings: Vec<&str> = err.lines().filter(|l| l.starts_with("warning: ")).collect();
    assert_eq!(warnings.len(), 1, "{err}");
    assert!(warnings[0].contains("motion_method"), "{err}");

    let log = ThreadLog::start();
    let (_, err) = run(&site, &["yard", "--detect", "on"]).unwrap();
    assert!(!err.contains("warning: "), "{err}");
    let repaired = [
        "setting=\"motion_method\" ",
        "old=\"unknown\" ",
        "new=\"average\" ",
    ];
    assert_eq!(log.matching(&repaired).len(), 1, "{}", log.text());
    assert_eq!(log.matching(&[CHANGED]).len(), 2);
    assert_eq!(stored(&site, "yard").method, MotionMethod::Average);
}

#[test]
fn an_unknown_camera_is_not_found_and_nothing_is_created() {
    let empty = Site::new();
    for args in [&["nobody"][..], &["nobody", "--detect", "on"]] {
        let err = run(&empty, args).unwrap_err();
        assert!(matches!(err, CameraCmdError::NotFound), "{err:?}");
        assert_eq!(err.exit_code(), 1);
        assert_eq!(empty.files().len(), 0);
    }
    let site = site();
    let log = ThreadLog::start();
    for args in [&["nobody"][..], &["nobody", "--detect", "on"]] {
        let err = run(&site, args).unwrap_err();
        assert!(matches!(err, CameraCmdError::NotFound), "{err:?}");
    }
    let err = run(&site, &["Bad Id"]).unwrap_err();
    assert!(matches!(err, CameraCmdError::Camera(_)), "{err:?}");
    assert_eq!(log.matching(&[CHANGED]), [""; 0]);
}
