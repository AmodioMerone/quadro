use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::*;

fn sample_index() -> Arc<Index> {
    let idx = Index::new();
    let mut v = Volume::new("C:", true);
    // radice 5 -> Users(10) -> mario(11) -> Documents(12)
    v.set(5, 5, ".", true, false);
    v.set(10, 5, "Users", true, false);
    v.set(11, 10, "mario", true, false);
    v.set(12, 11, "Documents", true, false);
    v.set(20, 12, "Cyber_policy_ISO27001.docx", false, false);
    v.set(21, 12, "cyber-checklist.md", false, false);
    v.set(22, 12, "report cyber.pdf", false, false);
    v.set(23, 10, "notes.txt", false, false);
    v.set(24, 5, "$MFT", false, true);
    idx.vols.write().unwrap().push(RwLock::new(v));
    idx
}

#[test]
fn ranking_filters_and_live_edits() {
    let idx = sample_index();
    let h = idx.search("cyber", Kind::All, 10);
    let names: Vec<_> = h.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names[0], "cyber-checklist.md", "{names:?}");
    assert_eq!(h.len(), 3);
    assert_eq!(h[0].path, r"C:\Users\mario\Documents\cyber-checklist.md");
    assert_eq!(idx.search("CYBER ext:pdf", Kind::All, 10).len(), 1);
    assert_eq!(idx.search("*.md", Kind::All, 10).len(), 1);
    assert_eq!(idx.search("cy", Kind::Documents, 10).len(), 3);
    assert_eq!(idx.search("dir: docu", Kind::All, 10)[0].name, "Documents");
    assert_eq!(idx.search("\"report cyber\"", Kind::All, 10).len(), 1);
    assert_eq!(idx.search("mft", Kind::All, 10)[0].name, "$MFT");
    // rinomina + eliminazione come le applica il watcher USN
    idx.with_volume(0, |v| {
        v.set(23, 12, "renamed.txt", false, false);
        v.remove(22);
    });
    assert_eq!(idx.search("renamed", Kind::All, 10)[0].path, r"C:\Users\mario\Documents\renamed.txt");
    assert_eq!(idx.search("report", Kind::All, 10).len(), 0);
    assert_eq!(idx.total(), 8);
}

fn wait_for(idx: &Index, name: &str, present: bool) -> Option<Hit> {
    let t0 = Instant::now();
    loop {
        let hit = idx.search(&format!("\"{name}\""), Kind::All, 5).into_iter().find(|h| h.name.eq_ignore_ascii_case(name));
        if hit.is_some() == present || t0.elapsed() > Duration::from_secs(20) {
            return hit;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// MFT + journal USN reali: in CI (runner Windows amministratore) con `cargo test -- --include-ignored`.
#[test]
#[ignore = "richiede Windows con privilegi di amministratore"]
fn live_mft_and_usn_journal() {
    assert!(crate::util::is_elevated(), "eseguire da un terminale amministratore");
    let pid = std::process::id();
    let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap();
    let dir_s = dir.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    // Sonda creata prima della scansione: verifica la ricostruzione del percorso completo dalla MFT.
    let probe_root = dir.join(format!("quadro-ci-mft-{pid}"));
    std::fs::create_dir_all(probe_root.join("sotto")).unwrap();
    let probe = format!("quadro-ci-sonda-{pid}.txt");
    std::fs::write(probe_root.join("sotto").join(&probe), b"x").unwrap();

    let idx = Index::new();
    idx.build(true);
    let t0 = Instant::now();
    while idx.built_at.lock().unwrap().is_none() || idx.building.load(Ordering::SeqCst) {
        assert!(t0.elapsed() < Duration::from_secs(300), "indice non pronto: {}", idx.status.lock().unwrap());
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = idx.status.lock().unwrap().clone();
    assert!(idx.is_full(), "{status}");
    assert!(idx.total() > 50_000, "{status}");
    eprintln!("{status}");

    // Percorsi ricostruiti dalla MFT.
    let hit = wait_for(&idx, &probe, true).expect("sonda non indicizzata");
    assert!(hit.path.eq_ignore_ascii_case(&format!(r"{dir_s}\quadro-ci-mft-{pid}\sotto\{probe}")), "{} vs {dir_s}", hit.path);
    std::fs::remove_dir_all(&probe_root).unwrap();
    // FSCTL_ENUM_USN_DATA restituisce un solo nome per record MFT: un file con più hard link
    // (es. System32 e WinSxS) compare con uno solo dei suoi percorsi.
    let hits = idx.search("kernel32.dll", Kind::All, 50);
    assert!(
        hits.iter().any(|h| {
            let p = h.path.to_lowercase();
            p.starts_with(r"c:\windows\") && p.ends_with(r"\kernel32.dll")
        }),
        "{:?}",
        hits.iter().map(|h| &h.path).collect::<Vec<_>>()
    );

    // Aggiornamenti in tempo reale dal journal: creazione, rinomina, eliminazione.
    let name = format!("quadro-ci-{pid}.txt");
    let p = dir.join(&name);
    std::fs::write(&p, b"x").unwrap();
    let hit = wait_for(&idx, &name, true).expect("file creato non indicizzato");
    assert!(hit.path.eq_ignore_ascii_case(&format!(r"{dir_s}\{name}")), "{} vs {dir_s}", hit.path);

    let renamed = name.replace(".txt", "-rinominato.txt");
    std::fs::rename(&p, dir.join(&renamed)).unwrap();
    assert!(wait_for(&idx, &renamed, true).is_some(), "rinomina non vista");
    assert!(wait_for(&idx, &name, false).is_none(), "vecchio nome ancora presente");

    std::fs::remove_file(dir.join(&renamed)).unwrap();
    assert!(wait_for(&idx, &renamed, false).is_none(), "eliminazione non vista");
}
