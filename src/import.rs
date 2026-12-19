//! Import a Stardock Fences layout.
//!
//! Backups live in %APPDATA%\Stardock\Fences\Backups as XML
//! (DailySnapshot*.xml). Groups and Icons are arrays of
//! pipe-delimited strings:
//!   group: id|x|y|w|h|0|Title` |\\.\DISPLAY1` |mx|my|mw|mh|0|0|255|0|PortalPath` |...
//!   icons: alternating path / "groupid|x|y|..." pairs.
use crate::model::{Config, Fence, FenceKind, Tab};
use std::collections::HashMap;
use std::path::PathBuf;

pub struct ImportReport {
    pub fences: Vec<Fence>,
    pub notes: Vec<String>,
    /// Customization/settings carried by a Picket backup
    /// (v2+). None for Fences backups and old v1 backups,
    /// which only carried the layout.
    pub settings: Option<Config>,
}

pub fn fences_backup_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_default().join("Stardock").join("Fences").join("Backups")
}

fn xml_strings(section: &str, xml: &str) -> Vec<String> {
    // <Section><ArrayOfString><string>..</string>..</ArrayOfString></Section>
    let mut out = Vec::new();
    let Some(start) = xml.find(&format!("<{section}>")) else { return out };
    let rest = &xml[start..];
    let end = rest.find(&format!("</{section}>")).unwrap_or(rest.len());
    let body = &rest[..end];
    let mut s = body;
    while let Some(a) = s.find("<string>") {
        let after = &s[a + 8..];
        let Some(b) = after.find("</string>") else { break };
        out.push(unescape(&after[..b]));
        s = &after[b + 9..];
    }
    out
}
fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">")
        .replace("&quot;", "\"").replace("&apos;", "'")
}
fn field<'a>(f: &[&'a str], i: usize) -> &'a str {
    f.get(i).map(|s| s.trim().trim_end_matches('`').trim()).unwrap_or("")
}
fn num(f: &[&str], i: usize) -> f32 { field(f, i).parse().unwrap_or(0.0) }

pub fn import_fences_xml(xml: &str) -> ImportReport {
    let mut notes = Vec::new();
    // icon membership: group id -> paths ordered by x then y
    let icon_strs = xml_strings("Icons", xml);
    let mut members: HashMap<String, Vec<(f32, f32, PathBuf)>> = HashMap::new();
    let mut i = 0;
    while i + 1 < icon_strs.len() {
        let (path, data) = (&icon_strs[i], &icon_strs[i + 1]);
        i += 2;
        let f: Vec<&str> = data.split('|').collect();
        if f.len() < 3 { continue; }
        members.entry(field(&f, 0).to_string()).or_default()
            .push((num(&f, 1), num(&f, 2), PathBuf::from(path.trim())));
    }

    let mut fences = Vec::new();
    for g in xml_strings("Groups", xml) {
        let f: Vec<&str> = g.split('|').collect();
        if f.len() < 17 { continue; } // count/version string etc.
        let (id, x, y, w, h) = (field(&f, 0), num(&f, 1), num(&f, 2), num(&f, 3), num(&f, 4));
        let title = field(&f, 6).replace('`', "")
            .replace("$DEFAULT$", "").replace('&', " & ")
            .split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() || w < 40.0 || h < 30.0 { continue; }
        let portal = field(&f, 16);
        let mut fence = if !portal.is_empty() {
            Fence::portal(&title, PathBuf::from(portal), x, y, w, h)
        } else {
            let mut items: Vec<(f32, f32, PathBuf)> =
                members.remove(id).unwrap_or_default();
            items.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap()
                .then(a.0.partial_cmp(&b.0).unwrap()));
            let mut fence = Fence::group(&title, x, y, w, h);
            fence.tabs = vec![Tab { title: title.clone(),
                kind: FenceKind::Group { items: items.into_iter().map(|t| t.2).collect() } }];
            fence
        };
        fence.title = title;
        // Edge-docked fences start rolled up, expand on hover.
        fence.rolled_up = true; // all imported fences start closed
        // Cap imported rects to a sane monitor size (Fences
        // coords can be in a different DPI space).
        fence.w = fence.w.clamp(180.0, 1400.0);
        fence.h = fence.h.clamp(120.0, 1000.0);
        fence.x = fence.x.clamp(0.0, 3840.0);
        fence.y = fence.y.clamp(0.0, 2160.0);
        fences.push(fence);
    }
    if fences.is_empty() {
        notes.push("No pickets recognised in that backup file.".into());
    } else {
        notes.push(format!("Imported {} picket(s) from backup file.", fences.len()));
    }
    ImportReport { fences, notes, settings: None }
}

pub fn picket_backup_dir() -> PathBuf {
    crate::model::config_dir().join("Backups")
}

fn newest_xml(dirs: &[PathBuf]) -> Option<PathBuf> {
    let mut xmls: Vec<PathBuf> = dirs.iter()
        .flat_map(|dir| std::fs::read_dir(dir)
            .map(|rd| rd.flatten().map(|e| e.path())
                .filter(|p| p.extension()
                    .map(|e| e.eq_ignore_ascii_case("xml")).unwrap_or(false))
                .collect::<Vec<_>>())
            .unwrap_or_default())
        .collect();
    xmls.sort_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
    xmls.pop()
}

/// Newest backup across BOTH the Fences Backups folder and
/// Picket's own daily-backup folder, whichever was written last.
pub fn import_latest_backup() -> ImportReport {
    let dirs = [fences_backup_dir(), picket_backup_dir()];
    match newest_xml(&dirs)
        .and_then(|p| std::fs::read_to_string(&p).ok().map(|xml| (p, xml))) {
        Some((path, xml)) => {
            let mut report = import_any_xml(&xml);
            let source = if path.starts_with(&dirs[1]) { "Picket" } else { "Fences" };
            report.notes.push(format!(
                "Used the newest backup: {} ({source}).",
                path.file_name().unwrap_or_default().to_string_lossy()));
            report
        }
        None => ImportReport { fences: vec![], settings: None, notes: vec![format!(
            "No backup file found in {} or {}.",
            dirs[0].display(), dirs[1].display())] },
    }
}

pub fn has_backup() -> bool {
    newest_xml(&[fences_backup_dir(), picket_backup_dir()]).is_some()
}

pub fn apply_import(cfg: &mut Config, report: ImportReport) -> Vec<String> {
    if !report.fences.is_empty() { cfg.fences = report.fences; }
    if let Some(mut settings) = report.settings {
        // Settings/customization from the backup; layout comes
        // from the pickets above, and resolution-derived state
        // (ui_scale, layout_screen) stays with this machine.
        settings.fences = std::mem::take(&mut cfg.fences);
        settings.layouts = std::mem::take(&mut cfg.layouts);
        settings.layout_scales =
            std::mem::take(&mut cfg.layout_scales);
        settings.ui_scale = cfg.ui_scale;
        settings.layout_screen =
            std::mem::take(&mut cfg.layout_screen);
        settings.layout_memory_v2 = cfg.layout_memory_v2;
        settings.last_backup_day =
            std::mem::take(&mut cfg.last_backup_day);
        settings.migrated = cfg.migrated;
        *cfg = settings;
    }
    report.notes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn xml_parse() {
        let xml = "<Groups><ArrayOfString><string>5</string>\
            <string>7|1144|400|282|191|0|Browsers` |\\\\.\\DISPLAY1` |0|0|2560|1600|0|0|255|0|` |-1|0|1|0|0|{GUID} |</string>\
            <string>38|665|10|431|672|0|W11-OS`(C:)` |\\\\.\\DISPLAY1` |0|0|2560|1440|0|0|255|0|C:\\` |-1|1|1|1|0|{GUID} |0|0|0|</string>\
            </ArrayOfString></Groups>\
            <Icons><ArrayOfString><string>C:\\Users\\x\\Desktop\\Chrome.lnk</string>\
            <string>7|1171|402|27|2|0|0|0|\\\\.\\DISPLAY1|0|2147483647|30602251||0|0|0</string>\
            </ArrayOfString></Icons>";
        let r = import_fences_xml(xml);
        assert_eq!(r.fences.len(), 2);
        assert_eq!(r.fences[0].title, "Browsers");
        assert_eq!((r.fences[0].x, r.fences[0].w), (1144.0, 282.0));
        match r.fences[0].kind() {
            FenceKind::Group { items } => assert_eq!(items.len(), 1),
            _ => panic!("expected group"),
        }
        match r.fences[1].kind() {
            FenceKind::Portal { path } => assert_eq!(path, &PathBuf::from("C:\\")),
            _ => panic!("expected portal"),
        }
    }
    #[test]
    fn backup_round_trips_settings_and_customization() {
        let mut cfg = Config::default();
        cfg.titlebar_height = 72.0;
        cfg.opacity = 0.8;
        cfg.hide_scrollbars = false;
        let mut f = Fence::group("Programs", 0.0, 0.0, 1044.0, 518.0);
        f.locked = true;
        f.sort = crate::model::SortMode::Date;
        f.icon_size = Some(48.0);
        f.excluded = vec![PathBuf::from("D:\\Desktop\\x.lnk")];
        cfg.fences = vec![f];
        let xml = export_xml(&cfg);
        let mut restored = Config::default();
        let notes = apply_import(&mut restored, import_any_xml(&xml));
        assert_eq!(restored.titlebar_height, 72.0);
        assert_eq!(restored.opacity, 0.8);
        assert!(!restored.hide_scrollbars);
        assert_eq!(restored.fences.len(), 1);
        assert!(restored.fences[0].locked);
        assert_eq!(restored.fences[0].sort,
            crate::model::SortMode::Date);
        assert_eq!(restored.fences[0].icon_size, Some(48.0));
        assert_eq!(restored.fences[0].excluded.len(), 1);
        assert!(notes.iter().any(|n| n.contains("Settings")));
        // Old v1 layout-only backup still imports, settings untouched.
        let v1 = "<PicketBackup version=\"1\"><Pickets>            <Picket title=\"Programs\" x=\"0\" y=\"0\" w=\"1044\"             h=\"518\" page=\"0\" rolledUp=\"true\">            <Tab title=\"Programs\"></Tab></Picket>            </Pickets></PicketBackup>";
        let mut cfg2 = Config::default();
        cfg2.titlebar_height = 40.0;
        apply_import(&mut cfg2, import_any_xml(v1));
        assert_eq!(cfg2.fences.len(), 1);
        assert_eq!(cfg2.titlebar_height, 40.0);
    }
    #[test]
    fn newest_across_both_folders() {
        let base = std::env::temp_dir()
            .join(format!("picket-newest-{}", std::process::id()));
        let (a, b) = (base.join("fences"), base.join("picket"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("old.xml"), "x").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(b.join("new.xml"), "x").unwrap();
        std::fs::write(b.join("ignore.txt"), "x").unwrap();
        assert_eq!(newest_xml(&[a, b]).unwrap()
            .file_name().unwrap(), "new.xml");
        let _ = std::fs::remove_dir_all(&base);
    }

}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Picket's own backup: readable XML for the layout, plus a
/// Settings block carrying every customization/setting and
/// the rules, so a restore brings back the whole setup, not
/// just where the pickets sat. Daily backups use this too.
pub fn export_xml(cfg: &Config) -> String {
    let mut s = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<PicketBackup version=\"2\">\n");
    // Settings-only config: layout lives in <Pickets> below,
    // resolution-derived state is not portable.
    let mut settings = cfg.clone();
    settings.fences = vec![];
    settings.layouts.clear();
    settings.layout_scales.clear();
    settings.layout_screen = String::new();
    settings.last_backup_day = String::new();
    if let Ok(json) = serde_json::to_string_pretty(&settings) {
        s += "  <Settings><![CDATA[\n";
        s += &json.replace("]]>", "]] >");
        s += "\n]]></Settings>\n";
    }
    s += "  <Pickets>\n";
    for f in &cfg.fences {
        let sort = match f.sort {
            crate::model::SortMode::Name => "Name",
            crate::model::SortMode::Type => "Type",
            crate::model::SortMode::Date => "Date",
        };
        s += &format!("    <Picket title=\"{}\" x=\"{}\" y=\"{}\" w=\"{}\" h=\"{}\" page=\"{}\" rolledUp=\"{}\" locked=\"{}\" keepOpen=\"{}\" widget=\"{}\" sort=\"{}\" listView=\"{}\" activeTab=\"{}\"",
            esc(&f.title), f.x, f.y, f.w, f.h, f.page, f.rolled_up,
            f.locked, f.keep_open, f.widget, sort, f.list_view,
            f.active_tab);
        if let Some(v) = f.icon_size {
            s += &format!(" iconSize=\"{v}\"");
        }
        if let Some(v) = f.opacity {
            s += &format!(" opacity=\"{v}\"");
        }
        if let Some(t) = f.tint {
            s += &format!(" tint=\"{},{},{}\"", t[0], t[1], t[2]);
        }
        s += ">\n";
        for tab in &f.tabs {
            match &tab.kind {
                FenceKind::Portal { path } => {
                    s += &format!("      <Tab title=\"{}\" portal=\"{}\" />\n",
                        esc(&tab.title), esc(&path.to_string_lossy()));
                }
                FenceKind::Group { items } => {
                    s += &format!("      <Tab title=\"{}\">\n", esc(&tab.title));
                    for it in items {
                        s += &format!("        <Icon>{}</Icon>\n",
                            esc(&it.to_string_lossy()));
                    }
                    s += "      </Tab>\n";
                }
            }
        }
        for ex in &f.excluded {
            s += &format!("      <Excluded>{}</Excluded>\n",
                esc(&ex.to_string_lossy()));
        }
        s += "    </Picket>\n";
    }
    s += "  </Pickets>\n</PicketBackup>\n";
    s
}

fn attr(tag: &str, name: &str) -> String {
    let pat = format!("{name}=\"");
    tag.find(&pat).map(|i| {
        let rest = &tag[i + pat.len()..];
        unescape(rest.split('"').next().unwrap_or(""))
    }).unwrap_or_default()
}

/// Import either a Picket XML backup or a Fences XML backup.
pub fn import_any_xml(xml: &str) -> ImportReport {
    if !xml.contains("<PicketBackup") {
        return import_fences_xml(xml);
    }
    let mut fences = Vec::new();
    let mut rest = xml;
    while let Some(a) = rest.find("<Picket ").or_else(|| rest.find("<Fence ")) {
        let after = &rest[a..];
        let Some(tag_end) = after.find('>') else { break };
        let tag = &after[..tag_end];
        let body_end = after.find("</Picket>")
            .or_else(|| after.find("</Fence>")).unwrap_or(after.len());
        let body = &after[tag_end..body_end];
        let title = attr(tag, "title");
        let num = |n: &str| attr(tag, n).parse::<f32>().unwrap_or(0.0);
        let mut fence = Fence::group(&title, num("x"), num("y"),
            num("w").max(220.0), num("h").max(120.0));
        fence.page = attr(tag, "page").parse().unwrap_or(0);
        fence.rolled_up = attr(tag, "rolledUp") == "true";
        fence.locked = attr(tag, "locked") == "true";
        fence.keep_open = attr(tag, "keepOpen") == "true";
        fence.widget = attr(tag, "widget") == "true";
        fence.list_view = attr(tag, "listView") == "true";
        fence.active_tab =
            attr(tag, "activeTab").parse().unwrap_or(0);
        fence.sort = match attr(tag, "sort").as_str() {
            "Type" => crate::model::SortMode::Type,
            "Date" => crate::model::SortMode::Date,
            _ => crate::model::SortMode::Name,
        };
        fence.icon_size = attr(tag, "iconSize").parse().ok();
        fence.opacity = attr(tag, "opacity").parse().ok();
        let tint: Vec<u8> = attr(tag, "tint").split(',')
            .filter_map(|v| v.trim().parse().ok()).collect();
        if tint.len() == 3 {
            fence.tint = Some([tint[0], tint[1], tint[2]]);
        }
        {
            let mut erest = body;
            while let Some(ea) = erest.find("<Excluded>") {
                let eafter = &erest[ea + 10..];
                let Some(ee) = eafter.find("</Excluded>") else { break };
                fence.excluded.push(
                    PathBuf::from(unescape(&eafter[..ee])));
                erest = &eafter[ee..];
            }
        }
        fence.tabs.clear();
        let mut trest = body;
        while let Some(ta) = trest.find("<Tab ") {
            let tafter = &trest[ta..];
            let Some(tt_end) = tafter.find('>') else { break };
            let ttag = &tafter[..tt_end];
            let ttitle = attr(ttag, "title");
            let portal = attr(ttag, "portal");
            if !portal.is_empty() {
                fence.tabs.push(Tab { title: ttitle,
                    kind: FenceKind::Portal { path: PathBuf::from(portal) } });
                trest = &tafter[tt_end..];
            } else {
                let tend = tafter.find("</Tab>").unwrap_or(tafter.len());
                let tbody = &tafter[tt_end..tend];
                let mut items = Vec::new();
                let mut irest = tbody;
                while let Some(ia) = irest.find("<Icon>") {
                    let iafter = &irest[ia + 6..];
                    let Some(ie) = iafter.find("</Icon>") else { break };
                    items.push(PathBuf::from(unescape(&iafter[..ie])));
                    irest = &iafter[ie..];
                }
                fence.tabs.push(Tab { title: ttitle,
                    kind: FenceKind::Group { items } });
                trest = &tafter[tend..];
            }
        }
        if fence.tabs.is_empty() {
            fence.tabs.push(Tab { title: title.clone(),
                kind: FenceKind::Group { items: vec![] } });
        }
        fence.title = title;
        fences.push(fence);
        rest = &after[body_end..];
    }
    // Settings block (v2+): JSON config inside CDATA.
    let settings = xml.find("<Settings><![CDATA[")
        .and_then(|a| {
            let rest = &xml[a + 19..];
            let end = rest.find("]]></Settings>")?;
            serde_json::from_str::<Config>(rest[..end].trim()).ok()
        });
    let mut notes = if fences.is_empty() {
        vec!["No pickets recognised in that backup file.".into()]
    } else {
        vec![format!("Imported {} picket(s) from backup file.", fences.len())]
    };
    if settings.is_some() {
        notes.push(
            "Settings and customization restored from backup.".into());
    }
    ImportReport { fences, notes, settings }
}
