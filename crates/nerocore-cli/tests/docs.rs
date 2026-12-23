//! Links in the documentation. README.md, CONTRIBUTING.md, LICENSE and `docs`
//! are also installed, as `/usr/share/doc/nerocore`. A relative link may lead
//! only to them. Links to other files of the repository are full addresses.
//! CHANGELOG.md has another name in the packages.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

const REPOSITORY: &str = "https://github.com/SomouthBothrasith/NeroCore/blob/main/";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(name: &str) -> String {
    fs::read_to_string(root().join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// The files of a folder, as `docs/faq.md`.
fn folder(name: &str) -> Vec<String> {
    let entries = fs::read_dir(root().join(name)).unwrap();
    let mut names: Vec<_> = entries
        .map(|e| format!("{name}/{}", e.unwrap().file_name().to_str().unwrap()))
        .collect();
    names.sort();
    names
}

/// Text without code blocks, in which `#` and `](` mean something else.
fn prose(text: &str) -> String {
    let mut code = false;
    let lines = text.lines().filter(|l| {
        let fence = l.trim_start().starts_with("```");
        code ^= fence;
        !code && !fence
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// The names that GitHub gives to the headings.
fn anchors(text: &str) -> Vec<String> {
    let mut seen = HashMap::new();
    let text = prose(text);
    let headings = text.lines().filter(|l| l.starts_with('#'));
    let anchors = headings.map(|l| {
        let title = l.trim_start_matches('#').trim().to_lowercase();
        let keep = |c: &char| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_');
        let name = title.chars().filter(keep).collect::<String>();
        let name = name.replace(' ', "-");
        let n = seen.entry(name.clone()).or_insert(0);
        *n += 1;
        match *n {
            1 => name,
            n => format!("{name}-{}", n - 1),
        }
    });
    anchors.collect()
}

fn links(text: &str) -> Vec<String> {
    // Also `<img src="…">`, which can have a size.
    [("](", ')'), ("src=\"", '"')]
        .iter()
        .flat_map(|(start, end)| text.split(start).skip(1).map(|p| p.split_once(*end)))
        .filter_map(|p| Some(p?.0.to_owned()))
        .collect()
}

/// `docs/../README.md` as `README.md`.
fn join(folder: &str, target: &str) -> String {
    let mut parts: Vec<_> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in target.split('/') {
        match part {
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts.join("/")
}

fn check(file: &str, link: &str, installed: &[String]) -> Result<(), String> {
    let anchored = |name: &str, anchor: &str| {
        let known = !name.ends_with(".md") || anchors(&read(name)).iter().any(|a| a == anchor);
        if anchor.is_empty() || known {
            Ok(())
        } else {
            Err(format!("{file}: {name} has no #{anchor}"))
        }
    };
    if let Some(path) = link.strip_prefix(REPOSITORY) {
        let (path, anchor) = path.split_once('#').unwrap_or((path, ""));
        if !root().join(path).is_file() {
            return Err(format!("{file}: there is no {path}"));
        }
        return anchored(path, anchor);
    }
    if link.starts_with("https://") {
        return Ok(());
    }
    let (path, anchor) = link.split_once('#').unwrap_or((link, ""));
    let name = if path.is_empty() {
        file.to_owned()
    } else {
        join(file.rsplit_once('/').map_or("", |f| f.0), path)
    };
    if !path.is_empty() && !installed.contains(&name) {
        return Err(format!("{file}: {link} is not installed with it"));
    }
    anchored(&name, anchor)
}

#[test]
fn every_link_in_the_documentation_leads_somewhere() {
    let docs = folder("docs");
    let mut installed = docs.clone();
    installed.extend(["README.md", "CONTRIBUTING.md", "LICENSE"].map(Into::into));
    let mut pages: Vec<_> = installed
        .iter()
        .filter(|f| f.ends_with(".md"))
        .cloned()
        .collect();
    pages.push("CHANGELOG.md".into());
    let mut problems = Vec::new();
    let mut count = 0;
    for page in &pages {
        for link in links(&prose(&read(page))) {
            count += 1;
            problems.extend(check(page, &link, &installed).err());
        }
    }
    for form in folder(".github/ISSUE_TEMPLATE") {
        let text = read(&form);
        for part in text.split(REPOSITORY).skip(1) {
            let end = part.find([')', '\n']).unwrap_or(part.len());
            let link = format!("{REPOSITORY}{}", part[..end].trim());
            problems.extend(check(&form, &link, &installed).err());
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(count > 100, "only {count} links were found");
    // Every document can be found from the first page or the list behind it.
    let (readme, list) = (read("README.md"), read("docs/README.md"));
    for doc in &docs {
        let name = doc.strip_prefix("docs/").unwrap();
        let found = links(&readme).contains(doc) || links(&list).iter().any(|l| l == name);
        assert!(found, "{doc}");
    }
    // The pictures are part of every package.
    for picture in docs.iter().filter(|d| d.ends_with(".png")) {
        let size = fs::metadata(root().join(picture)).unwrap().len();
        assert!(size < 100_000, "{picture} has {size} bytes");
    }
    let icon = read("packaging/linux/org.nerocore.NeroCore.svg");
    assert!(
        read("docs/logo.svg") == icon,
        "docs/logo.svg is an old icon"
    );
}
