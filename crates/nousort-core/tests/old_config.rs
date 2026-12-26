//! `data/config-0.1.0.toml` was written by nousort 0.1.0 itself. Never edit
//! it: every later version has to load it with nothing lost.

use nousort_core::*;

const OLD: &str = include_str!("data/config-0.1.0.toml");

#[test]
fn config_of_0_1_0_loads_with_nothing_lost() {
    let c = Config::parse(OLD).unwrap();
    assert_eq!(c.paused_until, Some(i64::MAX));
    let changed = Settings { stable_secs: 42, journal_days: 90, autostart: false, ..Settings::default() };
    let mut skip = changed.skip_exts.clone();
    skip.push("blend1".into());
    assert_eq!(c.settings, Settings { skip_exts: skip, ..changed });
    assert_eq!(c.folders, Config::default_first_run(1_760_000_000).folders);

    // Eleven default rules of 0.1.0, then the user's own two.
    assert_eq!(c.rules.iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 111, 112]);
    assert_eq!(c.rules[0].name_glob.as_deref(), Some("screenshot*|screen shot*"));
    assert_eq!(c.rules[0].dest, Some("{Pictures}\\Screenshots\\{yyyy-MM}".parse().unwrap()));
    assert_eq!((c.rules[6].category, c.rules[10].category), (Some(Category::Text), None));
    assert_eq!(c.rules[10].dest, None);
    let own = Rule {
        id: 111,
        enabled: false,
        exts: vec!["RAW".into()],
        name_glob: Some("*faktur*|scan_??".into()),
        size: SizeCond::GreaterThan(5_000_000),
        dest: Some(PathSpec::Absolute("D:\\Foto\\{yyyy-MM}".into())),
        conflict: Conflict::Skip,
        ..Rule::default()
    };
    assert_eq!(c.rules[11], own);
    // 0.1.0 saved any {token}. Such a rule loads, and saving it again is refused.
    assert_eq!(c.rules[12].dest, Some(PathSpec::Absolute("D:\\{Year}\\x".into())));
    assert!(c.rules[12].problem().is_some());
    assert!(c.rules[..12].iter().all(|r| r.problem().is_none()));

    // Written by this version and read again: the same.
    assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
}
