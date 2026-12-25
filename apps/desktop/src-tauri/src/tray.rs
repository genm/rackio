//! Tray state, menus, main-thread updates, and daemon polling.

use crate::{load_fleet_snapshot, tray_badges::TrayBadges};
use serde::Deserialize;
use std::{sync::Mutex, time::Duration};
use tauri::{
    AppHandle, Manager, Runtime,
    image::Image,
    menu::{IconMenuItem, Menu, MenuBuilder, MenuItem, Submenu},
    tray::TrayIconBuilder,
};

/// The one status item. The whole rack shares it, so its width does not grow
/// with the number of machines.
const TRAY_ID: &str = "rackio-status";

/// The items of the menu currently attached to the status item.
pub(crate) struct TrayRegistry<R: Runtime = tauri::Wry> {
    menu: Mutex<Option<TrayMenuState<R>>>,
}

impl<R: Runtime> Default for TrayRegistry<R> {
    fn default() -> Self {
        Self {
            menu: Mutex::default(),
        }
    }
}

struct TraySectionItems<R: Runtime> {
    submenu: Submenu<R>,
    gauges: Vec<IconMenuItem<R>>,
    link: MenuItem<R>,
}

impl<R: Runtime> Clone for TraySectionItems<R> {
    fn clone(&self) -> Self {
        Self {
            submenu: self.submenu.clone(),
            gauges: self.gauges.clone(),
            link: self.link.clone(),
        }
    }
}

struct TrayMenuState<R: Runtime> {
    sections: Vec<TraySectionItems<R>>,
}

impl<R: Runtime> Clone for TrayMenuState<R> {
    fn clone(&self) -> Self {
        Self {
            sections: self.sections.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct TrayFleetSnapshot {
    daemon: String,
    nodes: Vec<TrayNodeSnapshot>,
}

#[derive(Debug, Deserialize)]
struct TrayNodeSnapshot {
    name: String,
    /// The one glyph that stands for this machine on the status item, resolved
    /// by `tray_badges` (the operator's icon, or the name's initial).
    #[serde(rename = "trayLabel")]
    tray_label: String,
    state: String,
    path: String,
    #[serde(rename = "cpuPercent")]
    cpu_percent: Option<f64>,
    #[serde(rename = "memoryUsedBytes")]
    memory_used_bytes: Option<u64>,
    #[serde(rename = "memoryTotalBytes")]
    memory_total_bytes: Option<u64>,
    #[serde(rename = "swapUsedBytes")]
    swap_used_bytes: Option<u64>,
    #[serde(rename = "swapTotalBytes")]
    swap_total_bytes: Option<u64>,
    #[serde(rename = "diskUsedBytes")]
    disk_used_bytes: Option<u64>,
    #[serde(rename = "diskTotalBytes")]
    disk_total_bytes: Option<u64>,
    /// Which filesystem the disk figure belongs to; absent on a machine that
    /// reported none.
    #[serde(rename = "diskMount")]
    disk_mount: Option<String>,
    #[serde(rename = "networkReceivedBytesPerSecond")]
    network_received_bytes_per_second: Option<u64>,
    #[serde(rename = "networkSentBytesPerSecond")]
    network_sent_bytes_per_second: Option<u64>,
    #[serde(rename = "uptimeSeconds")]
    uptime_seconds: Option<u64>,
    temperature: Option<TrayTemperature>,
    #[serde(rename = "rttMs")]
    rtt_ms: Option<u64>,
    /// The machine's own explanation of its state. Peer-supplied text.
    detail: Option<String>,
    /// Resources at or past the level of the machine's own alert rules, most
    /// urgent first. Empty for an agent too old to publish them.
    #[serde(default)]
    pressures: Vec<TrayPressure>,
}

#[derive(Debug, Clone, Deserialize)]
struct TrayPressure {
    metric: String,
    severity: String,
    sustained: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resource {
    Cpu,
    Memory,
    Swap,
    Disk,
    Temperature,
}

impl Resource {
    fn from_metric(metric: &str) -> Option<Self> {
        match metric {
            "cpu_percent" => Some(Self::Cpu),
            "memory_percent" => Some(Self::Memory),
            "swap_percent" => Some(Self::Swap),
            "disk_percent" => Some(Self::Disk),
            "temperature_celsius" | "temperature_headroom_celsius" => Some(Self::Temperature),
            _ => None,
        }
    }

    /// The resource's initial as 5×7 pixel rows, most significant bit left.
    ///
    /// Drawn into the icon because the icon is the only thing every OS shows
    /// without a hover: Windows ignores a tray item's title.
    const fn glyph(self) -> [u8; 7] {
        match self {
            Self::Cpu => [
                0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
            ],
            Self::Memory => [
                0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001,
            ],
            Self::Swap => [
                0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110,
            ],
            Self::Disk => [
                0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
            ],
            Self::Temperature => [
                0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100,
            ],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Swap => "Swap",
            Self::Disk => "Disk",
            Self::Temperature => "Temperature",
        }
    }

    /// The bare figure, such as `96%`, for a place where the icon already names
    /// the resource.
    fn value(self, node: &TrayNodeSnapshot) -> String {
        match self {
            Self::Cpu => percentage_label(node.cpu_percent),
            Self::Memory => memory_percentage_label(node),
            Self::Swap => swap_percentage_label(node),
            Self::Disk => disk_percentage_label(node),
            Self::Temperature => node.temperature.as_ref().map_or_else(
                || String::from("—"),
                |temperature| format!("{:.0} °C", temperature.celsius),
            ),
        }
    }

    /// The named reading, such as `Disk 96%`.
    fn reading(self, node: &TrayNodeSnapshot) -> String {
        format!("{} {}", self.name(), self.value(node))
    }
}

/// A resource shortage as the tray draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shortage {
    resource: Resource,
    color: [u8; 4],
    /// `false` while the breach has not lasted as long as its rule asks; the
    /// machine's state and notifications are then still untouched.
    sustained: bool,
}

/// The shortages worth showing for this machine, most urgent first.
///
/// A machine nobody can reach still carries the last list it published. Marking
/// it would present old readings as current, so those states show themselves.
/// `degraded` is kept: a full disk is a common reason for storage to degrade.
fn shortages(node: &TrayNodeSnapshot) -> Vec<Shortage> {
    if !matches!(
        node.state.as_str(),
        "healthy" | "warning" | "critical" | "degraded"
    ) {
        return Vec::new();
    }
    node.pressures
        .iter()
        .filter_map(|pressure| {
            Some(Shortage {
                resource: Resource::from_metric(&pressure.metric)?,
                color: match pressure.severity.as_str() {
                    "warning" => WARNING_COLOR,
                    "critical" => CRITICAL_COLOR,
                    _ => return None,
                },
                sustained: pressure.sustained,
            })
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct TrayTemperature {
    label: String,
    celsius: f64,
}

/// One metric row inside a machine's hover submenu: a text label and, when the
/// reading exists, a horizontal bar gauge rendered as the row's icon. The fill
/// is stored in basis points (0..=10 000) so the model stays `Eq`-comparable in
/// tests; the pixel rendering happens only at menu-build time.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrayGauge {
    text: String,
    fill_basis_points: Option<u16>,
    /// Severity is owned by the user-configurable alert rules (rackio-core).
    /// A row takes the colour of its own rule's verdict when the machine
    /// published one, and the machine's state colour otherwise. A hard-coded
    /// threshold set in the tray would drift from what the user configured.
    color: [u8; 4],
}

/// One machine's entry in the click menu: a hover submenu (`▸`) whose title
/// carries the at-a-glance identity (`● Mac — Healthy`) and whose rows carry
/// the bar-gauge metrics. The top-level menu therefore stays one row per
/// machine no matter how large the fleet is.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TraySection {
    header: String,
    gauges: Vec<TrayGauge>,
    link: String,
}

/// Neutral fill for sections that have no live machine behind them (daemon
/// fallback, unknown state). Matches the `stale` grey.
const NEUTRAL_COLOR: [u8; 4] = [164, 173, 168, 255];
const HEALTHY_COLOR: [u8; 4] = [84, 217, 139, 255];
const WARNING_COLOR: [u8; 4] = [230, 189, 89, 255];
const CRITICAL_COLOR: [u8; 4] = [255, 111, 103, 255];

fn tray_state_color(state: &str) -> [u8; 4] {
    match state {
        "healthy" => HEALTHY_COLOR,
        "warning" | "degraded" => WARNING_COLOR,
        "critical" | "offline" | "auth_error" | "incompatible" | "daemon_unavailable" => {
            CRITICAL_COLOR
        }
        // `stale`, and any state this viewer does not know: never a colour that
        // claims a verdict.
        _ => NEUTRAL_COLOR,
    }
}

pub(crate) fn show_dashboard<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn tray_event_handler<R: Runtime>(app: &AppHandle<R>, event: &tauri::menu::MenuEvent) {
    match event.id().as_ref() {
        "show" => show_dashboard(app),
        "quit" => app.exit(0),
        _ => {}
    }
}

fn tray_menu<R: Runtime, M: Manager<R>>(
    app: &M,
    sections: &[TraySection],
) -> Result<(Menu<R>, TrayMenuState<R>), tauri::Error> {
    let mut builder = MenuBuilder::new(app);
    let mut section_items = Vec::with_capacity(sections.len());
    for (section_index, section) in sections.iter().enumerate() {
        let submenu = Submenu::with_id(
            app,
            format!("machine-section-{section_index}"),
            &section.header,
            true,
        )?;
        let mut gauge_items = Vec::with_capacity(section.gauges.len());
        for (gauge_index, gauge) in section.gauges.iter().enumerate() {
            let item = IconMenuItem::with_id(
                app,
                format!("machine-gauge-{section_index}-{gauge_index}"),
                &gauge.text,
                false,
                gauge_image(gauge),
                None::<&str>,
            )?;
            submenu.append(&item)?;
            gauge_items.push(item);
        }
        let link = MenuItem::with_id(
            app,
            format!("machine-link-{section_index}"),
            &section.link,
            false,
            None::<&str>,
        )?;
        submenu.append(&link)?;
        builder = builder.item(&submenu);
        section_items.push(TraySectionItems {
            submenu,
            gauges: gauge_items,
            link,
        });
    }
    let show = MenuItem::with_id(app, "show", "Open dashboard", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = builder.separator().item(&show).item(&quit).build()?;
    Ok((
        menu,
        TrayMenuState {
            sections: section_items,
        },
    ))
}

fn status_section(message: &str) -> TraySection {
    TraySection {
        header: message.to_owned(),
        gauges: vec![
            TrayGauge {
                text: String::from("CPU —"),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
            TrayGauge {
                text: String::from("Memory —"),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
            TrayGauge {
                text: String::from("Disk —"),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
            TrayGauge {
                text: String::from("Temperature —"),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
        ],
        link: String::from("—"),
    }
}

/// Refresh the existing menu items in place. Returns `false` when the new
/// sections do not match the shape of the menu that was built, so the caller
/// rebuilds instead of writing one machine's metrics onto another's rows.
fn update_tray_menu<R: Runtime>(menu: &TrayMenuState<R>, sections: &[TraySection]) -> bool {
    if menu.sections.len() != sections.len()
        || menu
            .sections
            .iter()
            .zip(sections)
            .any(|(items, section)| items.gauges.len() != section.gauges.len())
    {
        return false;
    }
    for (items, section) in menu.sections.iter().zip(sections) {
        let _ = items.submenu.set_text(&section.header);
        for (item, gauge) in items.gauges.iter().zip(&section.gauges) {
            let _ = item.set_text(&gauge.text);
            let _ = item.set_icon(gauge_image(gauge));
        }
        let _ = items.link.set_text(&section.link);
    }
    true
}

fn upsert_tray<R: Runtime>(
    app: &AppHandle<R>,
    icon: Image<'static>,
    title: &str,
    tooltip: &str,
    sections: &[TraySection],
) -> Result<(), String> {
    let build_menu =
        || tray_menu(app, sections).map_err(|error| format!("Could not build tray menu: {error}"));
    let registry = app.state::<TrayRegistry<R>>();
    let remember = |menu_state| {
        if let Ok(mut menu) = registry.menu.lock() {
            *menu = Some(menu_state);
        }
    };
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        tray.set_icon(Some(icon))
            .map_err(|error| format!("Could not update the tray icon: {error}"))?;
        tray.set_title(Some(title))
            .map_err(|error| format!("Could not update the tray title: {error}"))?;
        tray.set_tooltip(Some(tooltip))
            .map_err(|error| format!("Could not update the tray tooltip: {error}"))?;
        let existing_menu = registry.menu.lock().ok().and_then(|menu| menu.clone());
        // Updating menu items in place keeps an open macOS NSMenu alive.
        // Replacing the menu causes AppKit to dismiss it on the next poll, so
        // only rebuild when the section shape no longer matches: a machine was
        // paired or removed, or the agent came or went.
        if !existing_menu.is_some_and(|menu| update_tray_menu(&menu, sections)) {
            let (menu, menu_state) = build_menu()?;
            tray.set_menu(Some(menu))
                .map_err(|error| format!("Could not update the tray menu: {error}"))?;
            remember(menu_state);
        }
        return Ok(());
    }

    let (menu, menu_state) = build_menu()?;
    TrayIconBuilder::with_id(TRAY_ID)
        // The state colour is part of the signal, so the icon is deliberately
        // not a template image (the default); `icon_templated` would let macOS
        // recolour it to monochrome.
        .icon(icon)
        .title(title)
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| tray_event_handler(app, &event))
        .build(app)
        .map_err(|error| format!("Could not create the tray icon: {error}"))?;
    remember(menu_state);
    Ok(())
}

/// Show a condition of the agent itself, with no machine to name. The message
/// goes in the tooltip and the menu; the icon alone marks the menu bar.
fn update_status_tray(app: &AppHandle, state: &str, message: &str) {
    let sections = [status_section(message)];
    if let Err(error) = upsert_tray(app, state_icon(state), "", message, &sections) {
        tracing::error!(%error, "Could not show the agent status in the tray");
    }
}

fn update_fleet_tray(app: &AppHandle, nodes: &[TrayNodeSnapshot]) {
    let ranked = by_urgency(nodes);
    let Some(lead) = ranked.first() else {
        return;
    };
    // The menu keeps the fleet's own order: sorting it would move rows under
    // the pointer of an operator reading an open menu.
    let sections: Vec<TraySection> = nodes.iter().map(tray_section).collect();
    if let Err(error) = upsert_tray(
        app,
        machine_icon(lead),
        &fleet_title(&ranked),
        &fleet_tooltip(&ranked),
        &sections,
    ) {
        tracing::error!(%error, "Could not show the fleet in the tray");
    }
}

/// How much this machine needs an operator; zero is not at all.
///
/// The dashboard's state order, except that `critical`, and any machine with a
/// fired rule to show, come before the unreachable states. A laptop that is
/// simply switched off can stay `offline` for days, and it must not hide a disk
/// that is filling up somewhere else.
fn urgency(node: &TrayNodeSnapshot) -> u8 {
    match node.state.as_str() {
        "critical" => 7,
        "warning" | "degraded" if shortages(node).iter().any(|shortage| shortage.sustained) => 6,
        "offline" | "auth_error" | "incompatible" => 5,
        "stale" => 4,
        "warning" => 2,
        // An early sign, before the rule has fired.
        "healthy" => u8::from(!shortages(node).is_empty()),
        // `degraded`, and a state this viewer does not know: not known healthy.
        _ => 3,
    }
}

/// The machines, most urgent first; equals keep the fleet's order, so the
/// status item does not alternate between them.
fn by_urgency(nodes: &[TrayNodeSnapshot]) -> Vec<&TrayNodeSnapshot> {
    let mut ranked: Vec<&TrayNodeSnapshot> = nodes.iter().collect();
    ranked.sort_by_key(|node| std::cmp::Reverse(urgency(node)));
    ranked
}

/// The text beside the icon: none while every machine is healthy, so the rack
/// takes one icon's width until there is something to act on.
///
/// Then it says what the icon cannot: which machine, how short, and how many
/// other machines need attention (`S 96% +1`).
fn fleet_title(ranked: &[&TrayNodeSnapshot]) -> String {
    let attention = ranked.iter().filter(|node| urgency(node) > 0).count();
    let Some(lead) = ranked.first().filter(|_| attention > 0) else {
        return String::new();
    };
    let mut parts = vec![lead.tray_label.clone()];
    if let Some(shortage) = shortages(lead).first() {
        parts.push(shortage.resource.value(lead));
    }
    if attention > 1 {
        parts.push(format!("+{}", attention - 1));
    }
    parts.join(" ")
}

/// One line per machine, most urgent first.
fn fleet_tooltip(ranked: &[&TrayNodeSnapshot]) -> String {
    let lines: Vec<String> = ranked.iter().map(|node| tray_tooltip(node)).collect();
    let tooltip = lines.join("\n");
    if cfg!(windows) {
        windows_tooltip(&tooltip)
    } else {
        tooltip
    }
}

/// Windows holds 128 UTF-16 units including the terminator, and the tray
/// library copies a longer text without one. Cut it here, visibly; the menu
/// has the rest.
fn windows_tooltip(tooltip: &str) -> String {
    const MAX_UNITS: usize = 127;
    if tooltip.encode_utf16().count() <= MAX_UNITS {
        return tooltip.to_owned();
    }
    let mut units = '…'.len_utf16();
    let mut cut: String = tooltip
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units <= MAX_UNITS
        })
        .collect();
    cut.push('…');
    cut
}

/// Peer-supplied text on one line, whatever the peer sent.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

/// This machine's line in the tooltip.
///
/// What is short comes right after the name, so a cut does not take the reason
/// with it.
fn tray_tooltip(node: &TrayNodeSnapshot) -> String {
    let mut resources: Vec<Resource> = Vec::new();
    for resource in shortages(node)
        .iter()
        .map(|shortage| shortage.resource)
        .chain([Resource::Cpu, Resource::Memory, Resource::Disk])
    {
        if !resources.contains(&resource) {
            resources.push(resource);
        }
    }
    let mut parts = vec![
        one_line(&node.name),
        tray_state_label(&node.state).to_owned(),
    ];
    parts.extend(resources.iter().map(|resource| resource.reading(node)));
    parts.join(" · ")
}

/// The menu row that says why the machine is in its state.
///
/// Always present, so an alert that starts or ends never changes the menu's
/// shape: a rebuild would dismiss the menu the operator just opened to read it.
fn reason_label(node: &TrayNodeSnapshot) -> String {
    /// Display bound for a line a paired machine supplies. The dashboard card
    /// shows it whole.
    const MAX_CHARS: usize = 120;
    if let Some(detail) = node.detail.as_deref().filter(|detail| !detail.is_empty()) {
        let line: String = one_line(detail).chars().take(MAX_CHARS).collect();
        return if detail.chars().count() > MAX_CHARS {
            format!("{line}…")
        } else {
            line
        };
    }
    if let Some(building) = shortages(node).first() {
        return format!(
            "{} has reached its alert level, not sustained yet",
            building.resource.reading(node)
        );
    }
    if node.state == "healthy" {
        String::from("No active alert")
    } else {
        String::from("—")
    }
}

/// The colour of one resource's row: its own verdict if it is short, green if
/// the machine's alert is about something else, the state colour otherwise.
fn resource_color(node: &TrayNodeSnapshot, resource: Resource) -> [u8; 4] {
    let shortages = shortages(node);
    if let Some(shortage) = shortages
        .iter()
        .find(|shortage| shortage.resource == resource)
    {
        return shortage.color;
    }
    // `degraded` stays out: its readings are not trustworthy enough to clear.
    if matches!(node.state.as_str(), "warning" | "critical")
        && shortages.iter().any(|shortage| shortage.sustained)
    {
        return HEALTHY_COLOR;
    }
    tray_state_color(&node.state)
}

fn tray_section(node: &TrayNodeSnapshot) -> TraySection {
    TraySection {
        header: format!(
            "{} {} — {}",
            tray_state_symbol(&node.state),
            node.name,
            tray_state_label(&node.state)
        ),
        gauges: vec![
            TrayGauge {
                text: reason_label(node),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
            TrayGauge {
                text: format!("CPU {}", percentage_label(node.cpu_percent)),
                fill_basis_points: percent_basis_points(node.cpu_percent),
                color: resource_color(node, Resource::Cpu),
            },
            TrayGauge {
                text: format!("Memory {}", memory_percentage_label(node)),
                fill_basis_points: ratio_basis_points(
                    node.memory_used_bytes,
                    node.memory_total_bytes,
                ),
                color: resource_color(node, Resource::Memory),
            },
            swap_gauge(node),
            TrayGauge {
                // Named, because the figure is the fullest filesystem out
                // of several and the alert an operator saw names a mount.
                text: match node.disk_mount.as_deref() {
                    Some(mount) => format!("Disk {} {mount}", disk_percentage_label(node)),
                    None => format!("Disk {}", disk_percentage_label(node)),
                },
                fill_basis_points: ratio_basis_points(node.disk_used_bytes, node.disk_total_bytes),
                color: resource_color(node, Resource::Disk),
            },
            temperature_gauge(node),
            // No bar: a transfer rate and a boot time have no ceiling to
            // fill against, and inventing one would imply a limit the
            // machine never reported. They are here because the tray is
            // where an operator looks first, and "is it moving traffic?"
            // and "did it reboot?" are read at a glance.
            TrayGauge {
                text: format!("Net {}", network_label(node)),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
            TrayGauge {
                text: format!("Uptime {}", uptime_label(node.uptime_seconds)),
                fill_basis_points: None,
                color: NEUTRAL_COLOR,
            },
        ],
        link: link_label(node),
    }
}

/// Received and sent rates, or an em dash for a machine that reported neither.
fn network_label(node: &TrayNodeSnapshot) -> String {
    match (
        node.network_received_bytes_per_second,
        node.network_sent_bytes_per_second,
    ) {
        (None, None) => String::from("—"),
        (received, sent) => format!("↓{} ↑{}", rate_label(received), rate_label(sent)),
    }
}

fn rate_label(bytes_per_second: Option<u64>) -> String {
    bytes_per_second.map_or_else(
        || String::from("—"),
        |rate| format!("{}/s", byte_label(rate)),
    )
}

/// Binary units, matching `format.ts` exactly — one decimal from MiB up, whole
/// units below — so the tray and the dashboard cannot disagree about the same
/// machine. Integer arithmetic throughout: a float conversion would lose
/// precision on a large enough byte count.
fn byte_label(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes;
    let mut remainder = 0;
    let mut unit = 0;
    while value >= 1024 && unit + 1 < UNITS.len() {
        remainder = value % 1024;
        value /= 1024;
        unit += 1;
    }
    if unit > 1 {
        let mut tenths = (remainder * 10 + 512) / 1024;
        if tenths >= 10 {
            value += 1;
            tenths = 0;
        }
        return format!("{value}.{tenths} {}", UNITS[unit]);
    }
    if remainder * 2 >= 1024 {
        value += 1;
    }
    format!("{value} {}", UNITS[unit])
}

/// Two units at most, matching the dashboard: an operator reads uptime to tell
/// a machine that recovered from one that never restarted, and seconds of
/// precision serve neither. An unknown uptime is an em dash, never a zero that
/// would read as a machine that just booted.
fn uptime_label(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return String::from("—");
    };
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        return format!("{days}d {hours}h");
    }
    if hours > 0 {
        return format!("{hours}h {minutes}m");
    }
    if minutes > 0 {
        return format!("{minutes}m {}s", seconds % 60);
    }
    format!("{seconds}s")
}

/// Swap, distinguishing the two machines that both have no percentage: one has
/// no swap device at all, the other did not report a reading. An operator acts
/// differently on each, and a bar drawn at zero would claim idle swap on a
/// machine that has none.
fn swap_gauge(node: &TrayNodeSnapshot) -> TrayGauge {
    let text = match (node.swap_used_bytes, node.swap_total_bytes) {
        (_, Some(0)) => String::from("Swap none"),
        (Some(_), Some(_)) => format!("Swap {}", swap_percentage_label(node)),
        _ => String::from("Swap —"),
    };
    TrayGauge {
        text,
        fill_basis_points: ratio_basis_points(node.swap_used_bytes, node.swap_total_bytes),
        color: resource_color(node, Resource::Swap),
    }
}

/// The hottest sensor, named: an unattributed number would leave the operator
/// unable to tell a battery reading from a CPU package one. The gauge fill
/// maps 0–100 °C onto the bar, matching the dashboard's temperature axis; a
/// machine with no readable sensor shows an em dash and no bar rather than a
/// plausible zero.
fn temperature_gauge(node: &TrayNodeSnapshot) -> TrayGauge {
    node.temperature.as_ref().map_or_else(
        || TrayGauge {
            text: String::from("Temperature —"),
            fill_basis_points: None,
            color: NEUTRAL_COLOR,
        },
        |temperature| TrayGauge {
            text: format!(
                "Temperature {:.0} °C {}",
                temperature.celsius, temperature.label
            ),
            fill_basis_points: Some(scale_basis_points(temperature.celsius)),
            color: resource_color(node, Resource::Temperature),
        },
    )
}

/// Network path and RTT for the submenu's connectivity row, omitting the
/// readings a machine simply does not have; a machine with nothing to report
/// keeps an em-dash row so the section shape stays stable across polls (a
/// shape change forces a menu rebuild, which dismisses an open `NSMenu`).
fn link_label(node: &TrayNodeSnapshot) -> String {
    let mut parts = Vec::new();
    if let Some(path) = known_path_label(&node.path) {
        parts.push(path.to_owned());
    }
    if let Some(rtt) = node.rtt_ms {
        parts.push(format!("RTT {rtt} ms"));
    }
    if parts.is_empty() {
        String::from("—")
    } else {
        parts.join(" · ")
    }
}

/// An unknown path (typically the local machine, which has no network path to
/// itself) is omitted rather than labelled: health problems surface through
/// `state`, not through the path field.
fn known_path_label(path: &str) -> Option<&'static str> {
    match path {
        "lan_direct" => Some("LAN direct"),
        "wan_direct" => Some("WAN direct"),
        "relayed" => Some("Relayed"),
        _ => None,
    }
}

fn tray_state_symbol(state: &str) -> &str {
    match state {
        "healthy" => "●",
        "warning" | "degraded" => "▲",
        "stale" => "◌",
        "critical" | "offline" | "auth_error" | "incompatible" => "✕",
        _ => "?",
    }
}

fn percentage_label(value: Option<f64>) -> String {
    value.map_or_else(|| String::from("—"), |value| format!("{value:.0}%"))
}

fn percent_basis_points(value: Option<f64>) -> Option<u16> {
    value.map(scale_basis_points)
}

/// Maps a 0–100 scale reading (a percentage, or degrees Celsius for the
/// temperature gauge) onto gauge basis points.
// The clamp bounds the value to 0..=10 000 before the cast, so it can neither
// truncate nor go negative; a NaN clamps to the lower bound and yields 0.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scale_basis_points(value: f64) -> u16 {
    (value.clamp(0.0, 100.0) * 100.0).round() as u16
}

fn disk_percentage_label(node: &TrayNodeSnapshot) -> String {
    basis_points_label(ratio_basis_points(
        node.disk_used_bytes,
        node.disk_total_bytes,
    ))
}

fn swap_percentage_label(node: &TrayNodeSnapshot) -> String {
    basis_points_label(ratio_basis_points(
        node.swap_used_bytes,
        node.swap_total_bytes,
    ))
}

fn memory_percentage_label(node: &TrayNodeSnapshot) -> String {
    basis_points_label(ratio_basis_points(
        node.memory_used_bytes,
        node.memory_total_bytes,
    ))
}

fn ratio_basis_points(used: Option<u64>, total: Option<u64>) -> Option<u16> {
    match (used, total) {
        (Some(used), Some(total)) if total > 0 => {
            let basis_points = used
                .saturating_mul(10_000)
                .checked_div(total)
                .unwrap_or_default()
                .min(10_000);
            Some(u16::try_from(basis_points).unwrap_or(10_000))
        }
        _ => None,
    }
}

fn basis_points_label(basis_points: Option<u16>) -> String {
    basis_points.map_or_else(
        || String::from("—"),
        |basis_points| format!("{:.0}%", f64::from(basis_points) / 100.0),
    )
}

fn tray_state_label(state: &str) -> &str {
    match state {
        "healthy" => "Healthy",
        "warning" => "Warning",
        "stale" => "Stale",
        "critical" => "Critical",
        "offline" => "Offline",
        "auth_error" => "Authentication error",
        "incompatible" => "Incompatible agent",
        "degraded" => "Degraded",
        _ => "Unknown state",
    }
}

async fn update_tray_from_daemon(app: &AppHandle) {
    let badges = app.state::<TrayBadges>();
    let Ok(value) = load_fleet_snapshot(badges.inner()).await else {
        dispatch_tray_update(app, |app| {
            update_status_tray(app, "daemon_unavailable", "Agent unavailable");
        });
        return;
    };
    let Ok(snapshot) = serde_json::from_value::<TrayFleetSnapshot>(value) else {
        dispatch_tray_update(app, |app| {
            update_status_tray(app, "degraded", "Invalid agent snapshot");
        });
        return;
    };
    if snapshot.daemon == "connected" && !snapshot.nodes.is_empty() {
        dispatch_tray_update(app, move |app| {
            // AppKit status items must be mutated on Tauri's main thread;
            // the IPC poll stays off it.
            update_fleet_tray(app, &snapshot.nodes);
        });
    } else if snapshot.daemon == "connected" {
        dispatch_tray_update(app, |app| {
            update_status_tray(app, "warning", "No paired machines");
        });
    } else {
        dispatch_tray_update(app, |app| {
            update_status_tray(app, "degraded", "Invalid agent snapshot");
        });
    }
}

fn dispatch_tray_update<F>(app: &AppHandle, update: F)
where
    F: FnOnce(&AppHandle) + Send + 'static,
{
    let app_handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || update(&app_handle)) {
        tracing::error!(%error, "Could not dispatch tray update to the main thread");
    }
}

pub(crate) async fn run_tray_monitor(app: AppHandle) {
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    loop {
        ticker.tick().await;
        update_tray_from_daemon(&app).await;
    }
}

/// The machine's status icon: the most urgent shortage if it has one, its state
/// otherwise.
fn machine_icon(node: &TrayNodeSnapshot) -> Image<'static> {
    shortages(node).first().map_or_else(
        || state_icon(&node.state),
        |shortage| mark_image(shortage_pixels(*shortage)),
    )
}

/// Three times the 16 px Windows draws, so its downscale keeps whole pixels.
const MARK_SIZE: usize = 48;

fn mark_image(rgba: Vec<u8>) -> Image<'static> {
    let size = u32::try_from(MARK_SIZE).unwrap_or_default();
    Image::new_owned(rgba, size, size)
}

const INK: [u8; 4] = [24, 28, 26, 255];
const CLEAR: [u8; 4] = [0, 0, 0, 0];

/// A square naming the resource that is short: a dark letter on the severity
/// colour once the shortage has lasted as long as its rule asks, and the
/// reverse while it is still building. Both read on a light or a dark bar, and
/// they differ in more than how alarming the colour is.
fn shortage_pixels(shortage: Shortage) -> Vec<u8> {
    let (letter, body) = if shortage.sustained {
        (INK, shortage.color)
    } else {
        (shortage.color, INK)
    };
    letter_pixels(shortage.resource.glyph(), letter, body)
}

/// A 5×7 glyph on a rounded square.
fn letter_pixels(glyph: [u8; 7], letter: [u8; 4], body: [u8; 4]) -> Vec<u8> {
    const RADIUS: usize = 9;
    // The glyph's cells and margins are multiples of three for the same
    // reason as `MARK_SIZE`.
    const CELL: usize = 6;
    const LEFT: usize = 9;
    const TOP: usize = 3;
    let on_letter = |x: usize, y: usize| {
        let column = x.checked_sub(LEFT).map(|x| x / CELL);
        let row = y.checked_sub(TOP).and_then(|y| glyph.get(y / CELL));
        matches!((column, row), (Some(column @ 0..5), Some(row)) if (row >> (4 - column)) & 1 == 1)
    };
    draw_mark(|x, y| {
        let corner_x = RADIUS.saturating_sub(x.min(MARK_SIZE - 1 - x));
        let corner_y = RADIUS.saturating_sub(y.min(MARK_SIZE - 1 - y));
        if corner_x * corner_x + corner_y * corner_y > RADIUS * RADIUS {
            CLEAR
        } else if on_letter(x, y) {
            letter
        } else {
            body
        }
    })
}

fn draw_mark(pixel: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
    (0..MARK_SIZE)
        .flat_map(|y| (0..MARK_SIZE).map(move |x| (x, y)))
        .flat_map(|(x, y)| pixel(x, y))
        .collect()
}

fn state_icon(state: &str) -> Image<'static> {
    mark_image(state_pixels(state))
}

/// The state's shape in its colour: the same dot, triangle, ring and cross as
/// `tray_state_symbol` uses in the menu. The icon is the only thing every OS
/// shows, so colour cannot be its only signal.
fn state_pixels(state: &str) -> Vec<u8> {
    const QUESTION: [u8; 7] = [
        0b01110, 0b10001, 0b00001, 0b00110, 0b00100, 0b00000, 0b00100,
    ];
    let color = tray_state_color(state);
    // Offsets from the centre in half pixels, so every shape is symmetric.
    let shape: fn(usize, usize) -> bool = match state {
        "healthy" => |dx, dy| dx * dx + dy * dy <= 30 * 30,
        "stale" => |dx, dy| (19 * 19..=33 * 33).contains(&(dx * dx + dy * dy)),
        "critical" | "offline" | "auth_error" | "incompatible" | "daemon_unavailable" => {
            |dx, dy| dx.max(dy) <= 31 && dx.abs_diff(dy) <= 11
        }
        "warning" | "degraded" => {
            return draw_mark(|x, y| {
                // Widens evenly from the apex to a base 40 pixels across.
                let row = y.saturating_sub(6);
                if y < 42 && centre_offset(x) * 9 <= row * 10 {
                    color
                } else {
                    CLEAR
                }
            });
        }
        _ => return letter_pixels(QUESTION, INK, color),
    };
    draw_mark(|x, y| {
        if shape(centre_offset(x), centre_offset(y)) {
            color
        } else {
            CLEAR
        }
    })
}

/// Distance from the centre of the mark, in half pixels.
const fn centre_offset(position: usize) -> usize {
    (2 * position + 1).abs_diff(MARK_SIZE)
}

const GAUGE_WIDTH: usize = 56;
const GAUGE_HEIGHT: usize = 10;

fn gauge_fill_width(basis_points: u16) -> usize {
    usize::from(basis_points.min(10_000)) * GAUGE_WIDTH / 10_000
}

fn gauge_image(gauge: &TrayGauge) -> Option<Image<'static>> {
    gauge
        .fill_basis_points
        .map(|basis_points| gauge_icon(basis_points, gauge.color))
}

/// A horizontal bar gauge rendered as a menu-item icon: a translucent grey
/// track with the filled portion in the machine's state colour, so the metric
/// magnitudes can be compared at a glance across rows and machines.
fn gauge_icon(basis_points: u16, color: [u8; 4]) -> Image<'static> {
    const TRACK: [u8; 4] = [127, 127, 127, 56];
    let fill_width = gauge_fill_width(basis_points);
    let mut rgba = vec![0_u8; GAUGE_WIDTH * GAUGE_HEIGHT * 4];
    for y in 0..GAUGE_HEIGHT {
        for x in 0..GAUGE_WIDTH {
            let pixel = if x < fill_width { color } else { TRACK };
            let offset = (y * GAUGE_WIDTH + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&pixel);
        }
    }
    Image::new_owned(
        rgba,
        u32::try_from(GAUGE_WIDTH).unwrap_or_default(),
        u32::try_from(GAUGE_HEIGHT).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        CRITICAL_COLOR, GAUGE_WIDTH, HEALTHY_COLOR, MARK_SIZE, NEUTRAL_COLOR, Resource, Shortage,
        TrayGauge, TrayNodeSnapshot, TrayPressure, TraySection, TrayTemperature, WARNING_COLOR,
        by_urgency, fleet_title, fleet_tooltip, gauge_fill_width, link_label, reason_label,
        resource_color, shortage_pixels, shortages, state_pixels, status_section, tray_section,
        tray_state_color, tray_tooltip, windows_tooltip,
    };

    /// What the status item says beside its icon for these machines.
    fn title(nodes: &[TrayNodeSnapshot]) -> String {
        fleet_title(&by_urgency(nodes))
    }

    fn gauge(text: &str, fill_basis_points: Option<u16>, color: [u8; 4]) -> TrayGauge {
        TrayGauge {
            text: text.to_owned(),
            fill_basis_points,
            color,
        }
    }

    fn pressure(metric: &str, severity: &str, sustained: bool) -> TrayPressure {
        TrayPressure {
            metric: metric.to_owned(),
            severity: severity.to_owned(),
            sustained,
        }
    }

    /// A machine with a nearly full disk and an otherwise idle load.
    fn short_of_disk(state: &str, pressures: Vec<TrayPressure>) -> TrayNodeSnapshot {
        TrayNodeSnapshot {
            name: String::from("Server"),
            tray_label: String::from("S"),
            state: state.to_owned(),
            path: String::from("lan_direct"),
            cpu_percent: Some(97.0),
            memory_used_bytes: Some(30),
            memory_total_bytes: Some(100),
            swap_used_bytes: None,
            swap_total_bytes: None,
            disk_used_bytes: Some(96),
            disk_total_bytes: Some(100),
            disk_mount: Some(String::from("/data")),
            network_received_bytes_per_second: None,
            network_sent_bytes_per_second: None,
            uptime_seconds: None,
            temperature: None,
            rtt_ms: None,
            detail: None,
            pressures,
        }
    }

    #[test]
    fn a_full_disk_is_named_without_opening_the_menu() {
        let node = short_of_disk(
            "critical",
            vec![
                pressure("disk_percent", "critical", true),
                pressure("cpu_percent", "warning", false),
            ],
        );
        assert_eq!(title(std::slice::from_ref(&node)), "S 96%");
        assert_eq!(
            tray_tooltip(&node),
            "Server · Critical · Disk 96% · CPU 97% · Memory 30%"
        );
        // Only the rows a rule judged short stand out.
        assert_eq!(resource_color(&node, Resource::Disk), CRITICAL_COLOR);
        assert_eq!(resource_color(&node, Resource::Cpu), WARNING_COLOR);
        assert_eq!(resource_color(&node, Resource::Memory), HEALTHY_COLOR);
    }

    #[test]
    fn a_building_shortage_shows_early_without_claiming_an_alert() {
        let node = short_of_disk("healthy", vec![pressure("cpu_percent", "warning", false)]);
        assert_eq!(title(std::slice::from_ref(&node)), "S 97%");
        assert_eq!(
            reason_label(&node),
            "CPU 97% has reached its alert level, not sustained yet"
        );
        assert_eq!(tray_section(&node).header, "● Server — Healthy");
    }

    #[test]
    fn old_pressures_are_not_shown_for_a_machine_nobody_can_reach() {
        for state in ["stale", "offline", "auth_error", "incompatible"] {
            let node = short_of_disk(state, vec![pressure("disk_percent", "critical", true)]);
            assert_eq!(shortages(&node), Vec::new(), "{state}");
        }
        // A full disk is often why storage degraded, so there it stays.
        let node = short_of_disk("degraded", vec![pressure("disk_percent", "critical", true)]);
        assert_eq!(title(std::slice::from_ref(&node)), "S 96%");
        assert_eq!(resource_color(&node, Resource::Memory), WARNING_COLOR);
    }

    #[test]
    fn an_agent_too_old_to_publish_pressures_keeps_its_state() {
        let mut node = short_of_disk("critical", Vec::new());
        node.detail = Some(String::from("Disk /data 96% is at or above"));
        assert_eq!(title(std::slice::from_ref(&node)), "S");
        assert_eq!(reason_label(&node), "Disk /data 96% is at or above");
        // Nothing says which row is the cause, so none is cleared as fine.
        assert_eq!(resource_color(&node, Resource::Memory), CRITICAL_COLOR);
    }

    #[test]
    fn a_peers_reason_stays_one_bounded_line() {
        let mut node = short_of_disk("degraded", Vec::new());
        node.detail = Some(format!("first\nsecond{}", "あ".repeat(500)));
        let label = reason_label(&node);
        assert!(label.starts_with("first second"), "{label}");
        assert!(label.ends_with('…'));
        assert_eq!(label.chars().count(), 121);
        // The row exists either way, so an alert never reshapes an open menu.
        let idle = short_of_disk("healthy", Vec::new());
        assert_eq!(reason_label(&idle), "No active alert");
        assert_eq!(
            tray_section(&idle).gauges.len(),
            tray_section(&node).gauges.len()
        );
    }

    #[test]
    fn every_mark_is_distinct_by_shape_alone() {
        // Colour cannot be the only difference between two warnings.
        let mut shapes = HashSet::new();
        for resource in [
            Resource::Cpu,
            Resource::Memory,
            Resource::Swap,
            Resource::Disk,
            Resource::Temperature,
        ] {
            for sustained in [true, false] {
                let color = WARNING_COLOR;
                let pixels = shortage_pixels(Shortage {
                    resource,
                    color,
                    sustained,
                });
                assert_eq!(pixels.len(), MARK_SIZE * MARK_SIZE * 4);
                let shape: Vec<bool> = pixels.chunks(4).map(|pixel| pixel == color).collect();
                assert!(shapes.insert(shape), "{resource:?} {sustained}");
            }
        }
    }

    #[test]
    fn a_healthy_rack_takes_one_icon_however_many_machines_it_has() {
        let nodes: Vec<_> = (0..20)
            .map(|_| short_of_disk("healthy", Vec::new()))
            .collect();
        assert_eq!(title(&nodes), "");
        assert_eq!(fleet_tooltip(&by_urgency(&nodes)).lines().count(), 20);
    }

    #[test]
    fn the_most_urgent_machine_is_named_and_the_others_are_counted() {
        let named = |label: &str, state: &str, pressures| {
            let mut node = short_of_disk(state, pressures);
            node.tray_label = label.to_owned();
            node.name = label.to_owned();
            node
        };
        let full_disk = || vec![pressure("disk_percent", "critical", true)];
        let mut nodes = vec![
            named("H", "healthy", Vec::new()),
            named(
                "E",
                "healthy",
                vec![pressure("cpu_percent", "warning", false)],
            ),
        ];
        // An early sign outranks only the machines with nothing to say.
        assert_eq!(title(&nodes), "E 97%");
        nodes.push(named("W", "warning", Vec::new()));
        assert_eq!(title(&nodes), "W +1");
        nodes.push(named("O", "offline", full_disk()));
        // An unreachable machine's old reading is not shown as current.
        assert_eq!(title(&nodes), "O +2");
        // A machine left switched off must not hide a disk filling up, at
        // either severity.
        let filling = vec![pressure("disk_percent", "warning", true)];
        nodes.push(named("F", "warning", filling));
        assert_eq!(title(&nodes), "F 96% +3");
        nodes.push(named("C", "critical", full_disk()));
        assert_eq!(title(&nodes), "C 96% +4");
        let tooltip = fleet_tooltip(&by_urgency(&nodes));
        assert!(tooltip.starts_with("C · Critical · Disk 96%"), "{tooltip}");
        // Equals keep the fleet's order instead of alternating.
        nodes.push(named("D", "critical", full_disk()));
        assert_eq!(title(&nodes), "C 96% +5");
    }

    #[test]
    fn an_unknown_state_is_never_shown_as_healthy() {
        let nodes = [
            short_of_disk("healthy", Vec::new()),
            short_of_disk("from-the-future", Vec::new()),
        ];
        assert_eq!(title(&nodes), "S");
        assert!(tray_tooltip(&nodes[1]).starts_with("Server · Unknown state"));
        assert_eq!(tray_state_color("from-the-future"), NEUTRAL_COLOR);
    }

    #[test]
    fn states_differ_by_shape_and_not_only_by_colour() {
        let mut shapes = HashSet::new();
        for state in ["healthy", "warning", "stale", "offline", "from-the-future"] {
            let pixels = state_pixels(state);
            assert_eq!(pixels.len(), MARK_SIZE * MARK_SIZE * 4);
            let color = tray_state_color(state);
            let shape: Vec<bool> = pixels.chunks(4).map(|pixel| pixel == color).collect();
            assert!(shape.contains(&true), "{state}");
            assert!(shapes.insert(shape), "{state}");
        }
    }

    #[test]
    fn a_long_tooltip_leaves_windows_its_terminator() {
        assert_eq!(windows_tooltip("short"), "short");
        let exact = "a".repeat(127);
        assert_eq!(windows_tooltip(&exact), exact);
        for text in ["a".repeat(128), "🖥".repeat(100)] {
            let cut = windows_tooltip(&text);
            assert!(cut.ends_with('…'));
            assert!((126..=127).contains(&cut.encode_utf16().count()));
        }
    }

    #[test]
    fn a_machine_name_cannot_forge_a_second_tooltip_line() {
        let mut node = short_of_disk("offline", Vec::new());
        node.name = String::from("Server\nMac · Healthy");
        assert_eq!(fleet_tooltip(&[&node]).lines().count(), 1);
    }

    #[test]
    fn each_machine_gets_a_gauge_submenu() {
        let node = TrayNodeSnapshot {
            name: String::from("Server"),
            tray_label: String::from("S"),
            state: String::from("warning"),
            path: String::from("relayed"),
            cpu_percent: Some(60.0),
            memory_used_bytes: Some(30),
            memory_total_bytes: Some(100),
            swap_used_bytes: Some(10),
            swap_total_bytes: Some(100),
            disk_used_bytes: Some(45),
            disk_total_bytes: Some(100),
            disk_mount: Some(String::from("/data")),
            network_received_bytes_per_second: Some(6_144),
            network_sent_bytes_per_second: Some(1_536),
            uptime_seconds: Some(12 * 86_400 + 4 * 3_600),
            temperature: Some(TrayTemperature {
                label: String::from("CPU die"),
                celsius: 72.4,
            }),
            rtt_ms: None,
            detail: None,
            pressures: Vec::new(),
        };

        // The status item carries the machine's badge, not its full name; the
        // tooltip keeps the name.
        assert_eq!(title(std::slice::from_ref(&node)), "S");
        assert_eq!(
            tray_tooltip(&node),
            "Server · Warning · CPU 60% · Memory 30% · Disk 45%"
        );
        assert_eq!(
            tray_section(&node),
            TraySection {
                header: String::from("▲ Server — Warning"),
                gauges: vec![
                    gauge("—", None, NEUTRAL_COLOR),
                    gauge("CPU 60%", Some(6_000), WARNING_COLOR),
                    gauge("Memory 30%", Some(3_000), WARNING_COLOR),
                    gauge("Swap 10%", Some(1_000), WARNING_COLOR),
                    gauge("Disk 45% /data", Some(4_500), WARNING_COLOR),
                    gauge("Temperature 72 °C CPU die", Some(7_240), WARNING_COLOR),
                    gauge("Net ↓6 KiB/s ↑2 KiB/s", None, NEUTRAL_COLOR),
                    gauge("Uptime 12d 4h", None, NEUTRAL_COLOR),
                ],
                link: String::from("Relayed"),
            }
        );

        let steamdeck = TrayNodeSnapshot {
            name: String::from("steamdeck"),
            tray_label: String::from("🎮"),
            state: String::from("healthy"),
            path: String::from("lan_direct"),
            cpu_percent: None,
            memory_used_bytes: None,
            memory_total_bytes: None,
            swap_used_bytes: None,
            swap_total_bytes: None,
            disk_used_bytes: None,
            disk_total_bytes: None,
            disk_mount: None,
            network_received_bytes_per_second: None,
            network_sent_bytes_per_second: None,
            uptime_seconds: None,
            temperature: None,
            rtt_ms: Some(8),
            detail: None,
            pressures: Vec::new(),
        };
        assert_eq!(link_label(&steamdeck), "LAN direct · RTT 8 ms");
        // Missing readings render an em dash and no bar, never a plausible
        // zero-length gauge.
        assert_eq!(
            tray_section(&steamdeck).gauges,
            vec![
                gauge("No active alert", None, NEUTRAL_COLOR),
                gauge("CPU —", None, HEALTHY_COLOR),
                gauge("Memory —", None, HEALTHY_COLOR),
                gauge("Swap —", None, HEALTHY_COLOR),
                gauge("Disk —", None, HEALTHY_COLOR),
                gauge("Temperature —", None, NEUTRAL_COLOR),
                gauge("Net —", None, NEUTRAL_COLOR),
                gauge("Uptime —", None, NEUTRAL_COLOR),
            ]
        );
        assert_eq!(title(std::slice::from_ref(&steamdeck)), "");
    }

    #[test]
    fn byte_labels_match_the_dashboards_own_rounding() {
        // `format.ts` shows whole units through KiB and one decimal from MiB
        // up. Two surfaces reporting the same machine differently is a bug an
        // operator has no way to resolve.
        assert_eq!(super::byte_label(0), "0 B");
        assert_eq!(super::byte_label(6_144), "6 KiB");
        assert_eq!(super::byte_label(1_536), "2 KiB");
        assert_eq!(super::byte_label(2_097_152), "2.0 MiB");
        assert_eq!(super::byte_label(3_355_443), "3.2 MiB");
        // A remainder that rounds to a full unit carries instead of printing
        // the impossible "x.10".
        assert_eq!(super::byte_label(2_097_152 - 20), "2.0 MiB");
        // TiB is the largest unit either surface uses, so a huge count keeps
        // growing the number rather than inventing a PiB label.
        assert_eq!(super::byte_label(u64::MAX), "16777216.0 TiB");
    }

    #[test]
    fn the_tray_reports_the_same_metrics_the_dashboard_card_does() {
        // The tray is where an operator looks first. A metric the card shows
        // and the tray withholds is a metric they only find by opening the
        // window, which is the trip the tray exists to save.
        let node = TrayNodeSnapshot {
            name: String::from("Server"),
            tray_label: String::from("S"),
            state: String::from("healthy"),
            path: String::from("lan_direct"),
            cpu_percent: Some(10.0),
            memory_used_bytes: Some(1),
            memory_total_bytes: Some(4),
            swap_used_bytes: Some(1),
            swap_total_bytes: Some(2),
            disk_used_bytes: Some(1),
            disk_total_bytes: Some(4),
            disk_mount: Some(String::from("/")),
            network_received_bytes_per_second: Some(0),
            network_sent_bytes_per_second: Some(2_097_152),
            uptime_seconds: Some(3_600 * 5 + 120),
            temperature: None,
            rtt_ms: None,
            detail: None,
            pressures: Vec::new(),
        };

        let gauges = tray_section(&node).gauges;
        let labels: Vec<&str> = gauges
            .iter()
            // The first row is the reason for the state, not a metric.
            .skip(1)
            .map(|gauge| gauge.text.split_whitespace().next().unwrap_or_default())
            .collect();

        assert_eq!(
            labels,
            vec![
                "CPU",
                "Memory",
                "Swap",
                "Disk",
                "Temperature",
                "Net",
                "Uptime"
            ]
        );
        // A genuine zero rate is a reading, not a missing one.
        assert_eq!(
            gauges[6],
            gauge("Net ↓0 B/s ↑2.0 MiB/s", None, NEUTRAL_COLOR)
        );
        assert_eq!(gauges[7], gauge("Uptime 5h 2m", None, NEUTRAL_COLOR));
    }

    #[test]
    fn a_machine_with_no_connectivity_readings_keeps_a_stable_placeholder_row() {
        // The local machine has no network path to itself; the link row must
        // stay present (section shape stability keeps an open NSMenu alive)
        // but collapse to a single em dash.
        let local = TrayNodeSnapshot {
            name: String::from("Mac"),
            tray_label: String::from("M"),
            state: String::from("healthy"),
            path: String::from("unknown"),
            cpu_percent: Some(51.0),
            memory_used_bytes: Some(88),
            memory_total_bytes: Some(100),
            swap_used_bytes: Some(0),
            swap_total_bytes: Some(0),
            disk_used_bytes: Some(94),
            disk_total_bytes: Some(100),
            disk_mount: Some(String::from("/")),
            network_received_bytes_per_second: None,
            network_sent_bytes_per_second: None,
            uptime_seconds: Some(90),
            temperature: None,
            rtt_ms: None,
            detail: None,
            pressures: Vec::new(),
        };
        assert_eq!(link_label(&local), "—");
        assert_eq!(tray_section(&local).header, "● Mac — Healthy");
        // A machine with no swap device is not a machine with idle swap: it
        // says so in words and draws no bar.
        assert_eq!(
            tray_section(&local).gauges[3],
            gauge("Swap none", None, HEALTHY_COLOR)
        );
        // Under a day, uptime keeps its minutes: a machine that rebooted 90
        // seconds ago must be distinguishable from one that has been up a week.
        assert_eq!(
            tray_section(&local).gauges[7],
            gauge("Uptime 1m 30s", None, NEUTRAL_COLOR)
        );
    }

    #[test]
    fn a_degraded_daemon_renders_a_status_section_with_the_same_shape() {
        // The status fallback keeps the four-gauge shape of a machine section
        // so a daemon outage updates the open menu in place instead of
        // rebuilding (and dismissing) it.
        let section = status_section("Agent unavailable");
        assert_eq!(section.header, "Agent unavailable");
        assert_eq!(section.gauges.len(), 4);
        assert!(
            section
                .gauges
                .iter()
                .all(|gauge| gauge.fill_basis_points.is_none())
        );
        assert_eq!(section.link, "—");
    }

    #[test]
    fn gauge_fill_spans_the_bar_proportionally_and_saturates() {
        assert_eq!(gauge_fill_width(0), 0);
        assert_eq!(gauge_fill_width(5_000), GAUGE_WIDTH / 2);
        assert_eq!(gauge_fill_width(10_000), GAUGE_WIDTH);
        // An over-range reading must not overrun the icon buffer.
        assert_eq!(gauge_fill_width(u16::MAX), GAUGE_WIDTH);
    }
}
