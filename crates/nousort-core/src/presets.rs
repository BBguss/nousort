//! Ready-made rules the user can add with one click. They always come switched
//! off and with id 0 (a new id is given on save), and belong above the
//! existing rules: the first match wins, and most presets are narrower.

use serde::Serialize;

use crate::classify::Category;
use crate::paths::{KnownFolder, PathSpec};
use crate::rules::Rule;
use crate::tr;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub name: String,
    pub about: String,
    pub rules: Vec<Rule>,
}

fn rule(folder: KnownFolder, rest: &str) -> Rule {
    Rule { enabled: false, dest: Some(PathSpec::known(folder, rest)), ..Rule::default() }
}

fn exts(list: &[&str]) -> Vec<String> {
    list.iter().map(|e| e.to_string()).collect()
}

/// Every preset, in the order shown.
pub fn all() -> Vec<Preset> {
    use KnownFolder::*;
    let papers = exts(&["pdf", "doc", "docx", "ppt", "pptx", "xls", "xlsx", "odt", "odp", "ods", "rtf", "txt", "md"]);
    let named = |glob: &str, r: Rule| Rule { name_glob: Some(glob.into()), ..r };
    let of = |c: Category, r: Rule| Rule { category: Some(c), ..r };
    let p = |id, name, about, rules| Preset { id, name, about, rules };
    vec![
        p(
            "photos_by_month",
            tr!("Photos by month", "Foto per bulan"),
            tr!("Photos into Pictures by the month they were taken", "Foto ke Pictures menurut bulan diambil"),
            vec![Rule {
                exts: exts(&["jpg", "jpeg", "heic", "heif", "avif", "dng", "cr2", "nef", "arw"]),
                ..rule(Pictures, r"{taken:yyyy}\{taken:yyyy-MM}")
            }],
        ),
        p(
            "screenshots",
            tr!("Screenshots", "Tangkapan layar"),
            tr!("Screenshots into their own folder, by month", "Tangkapan layar ke foldernya sendiri, per bulan"),
            vec![named(
                "screenshot*|screen shot*|tangkapan layar*|cuplikan layar*",
                of(Category::Images, rule(Pictures, r"Screenshots\{yyyy-MM}")),
            )],
        ),
        p(
            "chat_media",
            tr!("Photos and videos from chats", "Foto dan video dari chat"),
            tr!("Pictures and videos saved from WhatsApp, by month", "Gambar dan video yang disimpan dari WhatsApp, per bulan"),
            vec![
                named("img-*-wa*|whatsapp image*", of(Category::Images, rule(Pictures, r"WhatsApp\{taken:yyyy-MM}"))),
                named("vid-*-wa*|whatsapp video*", of(Category::Videos, rule(Videos, r"WhatsApp\{taken:yyyy-MM}"))),
            ],
        ),
        p(
            "invoices",
            tr!("Invoices and receipts", "Faktur dan struk"),
            tr!("Invoices, bills and receipts into one folder per year", "Faktur, tagihan, dan struk ke satu folder per tahun"),
            vec![Rule {
                exts: exts(&["pdf", "jpg", "jpeg", "png", "xml"]),
                ..named("*invoice*|*receipt*|*faktur*|*tagihan*|*kwitansi*|*kuitansi*|*struk*", rule(Documents, r"Invoices\{yyyy}"))
            }],
        ),
        p(
            "school",
            tr!("School documents", "Dokumen sekolah"),
            tr!("Assignments, papers and course material", "Tugas, makalah, dan materi kuliah"),
            vec![Rule {
                exts: papers.clone(),
                ..named(
                    "*assignment*|*homework*|*lecture*|*syllabus*|*thesis*|*tugas*|*makalah*|*materi*|*kuliah*|*silabus*|*skripsi*",
                    rule(Documents, r"School\{yyyy}"),
                )
            }],
        ),
        p(
            "work",
            tr!("Work documents", "Dokumen kerja"),
            tr!("Contracts, proposals, reports and meeting notes", "Kontrak, proposal, laporan, dan catatan rapat"),
            vec![Rule {
                exts: papers,
                ..named(
                    "*contract*|*proposal*|*report*|*meeting*|*minutes*|*kontrak*|*laporan*|*rapat*|*notulen*",
                    rule(Documents, r"Work\{yyyy}"),
                )
            }],
        ),
        p(
            "videos_by_month",
            tr!("Videos by month", "Video per bulan"),
            tr!("Videos into one folder per month", "Video ke satu folder per bulan"),
            vec![of(Category::Videos, rule(Videos, "{yyyy-MM}"))],
        ),
        p(
            "books",
            tr!("E-books", "Buku elektronik"),
            tr!("E-books into their own folder", "Buku elektronik ke foldernya sendiri"),
            vec![Rule { exts: exts(&["epub", "mobi", "azw3", "cbz", "cbr"]), ..rule(Documents, "Books") }],
        ),
        p(
            "installers",
            tr!("Installers", "Installer"),
            tr!("Setup files into one folder", "File pemasang ke satu folder"),
            vec![of(Category::Installers, rule(Downloads, "Installers"))],
        ),
        p(
            "archives",
            tr!("Archives", "Arsip"),
            tr!("ZIP, RAR and other archives into one folder", "ZIP, RAR, dan arsip lain ke satu folder"),
            vec![of(Category::Archives, rule(Downloads, "Archives"))],
        ),
    ]
}

/// A preset next to the rules there are.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Offer {
    #[serde(flatten)]
    pub preset: Preset,
    /// Its rules that are not there yet: what adding it puts above the others.
    pub missing: Vec<Rule>,
    /// Rules that are exactly those of the preset, by id; on or off.
    pub have: Vec<u32>,
}

/// Every preset, and what of it `existing` has already.
pub fn offers(existing: &[Rule]) -> Vec<Offer> {
    let plain = |r: &Rule| Rule { id: 0, enabled: false, ..r.clone() };
    let offer = |preset: Preset| {
        let find = |r: &Rule| existing.iter().find(|e| plain(e) == *r).map(|e| e.id);
        let have = preset.rules.iter().filter_map(find).collect();
        let missing = preset.rules.iter().filter(|r| find(r).is_none()).cloned().collect();
        Offer { preset, missing, have }
    };
    all().into_iter().map(offer).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::{check_rules, default_rules, evaluate, FileFacts};

    #[test]
    fn every_preset_is_off_and_can_be_saved() {
        let mut ids = std::collections::HashSet::new();
        for p in all() {
            assert!(ids.insert(p.id), "{} twice", p.id);
            assert!(!p.rules.is_empty() && !p.name.is_empty() && !p.about.is_empty());
            assert_eq!(check_rules(&p.rules, &[]), Ok(()), "{}", p.id);
            assert!(p.rules.iter().all(|r| !r.enabled && r.id == 0 && r.has_condition()), "{}", p.id);
        }
    }

    fn rules_to_add(id: &str, existing: &[Rule]) -> Option<Vec<Rule>> {
        offers(existing).into_iter().find(|o| o.preset.id == id).map(|o| o.missing)
    }

    fn dest(id: &str, name: &str) -> Option<String> {
        let mut rules = rules_to_add(id, &[]).unwrap();
        rules.iter_mut().for_each(|r| r.enabled = true);
        evaluate(&rules, &FileFacts { name, size: 1, modified: 0 }).map(|(_, d)| d.to_string())
    }

    #[test]
    fn they_take_what_they_say() {
        for (id, name, want) in [
            ("photos_by_month", "IMG_20240517_120000.JPG", Some(r"{Pictures}\2024\2024-05")),
            ("photos_by_month", "Screenshot 1.png", None),
            ("screenshots", "Screenshot 2026-01-02.png", Some(r"{Pictures}\Screenshots\1970-01")),
            ("screenshots", "screenshot notes.txt", None),
            ("chat_media", "IMG-20240517-WA0001.jpg", Some(r"{Pictures}\WhatsApp\2024-05")),
            ("chat_media", "WhatsApp Video 2024-05-17 at 10.00.00.mp4", Some(r"{Videos}\WhatsApp\2024-05")),
            ("invoices", "ACME Invoice 12.pdf", Some(r"{Documents}\Invoices\1970")),
            ("invoices", "invoice.exe", None),
            ("school", "Tugas 3.docx", Some(r"{Documents}\School\1970")),
            ("work", "Laporan Q3.pdf", Some(r"{Documents}\Work\1970")),
            ("books", "a.epub", Some(r"{Documents}\Books")),
        ] {
            assert_eq!(dest(id, name).as_deref(), want, "{id}: {name}");
        }
    }

    #[test]
    fn nothing_is_added_twice() {
        let existing = default_rules();
        assert_eq!(rules_to_add("installers", &existing), Some(vec![]), "the default rules have it");
        let mut mine = rules_to_add("chat_media", &existing).unwrap();
        assert_eq!(mine.len(), 2);
        mine.truncate(1);
        (mine[0].id, mine[0].enabled) = (40, true);
        let offer = offers(&mine).into_iter().find(|o| o.preset.id == "chat_media").unwrap();
        assert_eq!((offer.missing.len(), offer.have), (1, vec![40]));
        assert_eq!(rules_to_add("nope", &existing), None);
    }
}
