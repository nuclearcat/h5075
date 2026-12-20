use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use async_channel::{Receiver, Sender};
use futures_util::StreamExt;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{interface, Connection, MatchRule, MessageStream, Proxy};

use crate::ble::BackendEvent;
use crate::icon_render::{render_badge_pixmaps, render_thermometer_pixmaps, SniPixmap};
use crate::protocol::{Psychrometrics, TempUnit};
use crate::storage::TrayMode;

const SNI_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER_SERVICE: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_IFACE: &str = "org.kde.StatusNotifierWatcher";
const XAYATANA_GUIDE: &str = " -99.9°C";

#[derive(Debug, Clone)]
pub struct TrayState {
    pub is_live: bool,
    pub syncing: bool,
    pub bluetooth_powered: bool,
    pub sensor_name: String,
    pub temp_c: Option<f64>,
    pub humidity_pct: Option<f64>,
    pub battery_pct: Option<u8>,
    pub rssi: Option<i16>,
    pub temp_unit: TempUnit,
    pub tray_mode: TrayMode,
    pub revision: u32,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            is_live: false,
            syncing: false,
            bluetooth_powered: true,
            sensor_name: "H5075".to_string(),
            temp_c: None,
            humidity_pct: None,
            battery_pct: None,
            rssi: None,
            temp_unit: TempUnit::Celsius,
            tray_mode: TrayMode::Auto,
            revision: 1,
        }
    }
}

impl TrayState {
    /// Text rendered natively in Ubuntu GNOME top bar via XAyatanaLabel.
    /// Empty when not receiving fresh BLE beacons so stale values are never shown.
    pub fn panel_label(&self) -> String {
        if let (true, Some(temp_c)) = (self.is_live, self.temp_c) {
            format!(" {}", self.temp_unit.format_temp_compact(temp_c))
        } else {
            String::new()
        }
    }

    pub fn tooltip_title(&self) -> String {
        if self.syncing {
            format!("{} — Syncing history…", self.sensor_name)
        } else if !self.bluetooth_powered {
            "H5075 Monitor — Bluetooth Off".to_string()
        } else if self.is_live {
            if let Some(t) = self.temp_c {
                format!("{} — {}", self.sensor_name, self.temp_unit.format_temp(t))
            } else {
                format!("{} — Live", self.sensor_name)
            }
        } else {
            "H5075 Monitor — Waiting for BLE beacon".to_string()
        }
    }

    pub fn tooltip_body(&self) -> String {
        let mut lines = Vec::new();
        if let (Some(t), Some(rh)) = (self.temp_c, self.humidity_pct) {
            let psy = Psychrometrics::from_reading(t, rh);
            let status_note = if self.is_live {
                "Live BLE beacon"
            } else {
                "Last known (waiting for beacon)"
            };
            lines.push(status_note.to_string());
            lines.push(format!(
                "Temp: {} ({}) · RH: {:.1}%",
                self.temp_unit.format_temp(t),
                self.temp_unit.other().format_temp(t),
                rh
            ));
            lines.push(format!(
                "Dew Point: {} · {}",
                self.temp_unit.format_temp(psy.dew_point_c),
                psy.comfort.label()
            ));
        } else if !self.bluetooth_powered {
            lines.push("Turn on Bluetooth to receive sensor beacons.".to_string());
        } else {
            lines.push("Scanning for Govee H5075 advertisements…".to_string());
        }
        if let Some(bat) = self.battery_pct {
            let mut line = format!("Battery: {bat}%");
            if let Some(rssi) = self.rssi {
                line.push_str(&format!(" · Signal: {rssi} dBm"));
            }
            lines.push(line);
        }
        lines.join("\n")
    }

    pub fn icon_pixmaps(&self) -> Vec<SniPixmap> {
        if self.is_live {
            if let Some(t) = self.temp_c {
                if self.tray_mode.should_draw_badge() {
                    let val = self.temp_unit.convert(t).round() as i32;
                    let badge = format!("{val}°");
                    return render_badge_pixmaps(&badge, t, self.syncing);
                }
                return render_thermometer_pixmaps(Some(t), self.syncing);
            }
        }
        render_thermometer_pixmaps(None, self.syncing)
    }
}

struct SharedTray {
    state: TrayState,
    pending_activation_token: Option<String>,
    events: Sender<BackendEvent>,
}

struct StatusNotifierItem {
    shared: Arc<Mutex<SharedTray>>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "io.github.h5075.Monitor"
    }

    #[zbus(property)]
    fn title(&self) -> String {
        self.shared.lock().unwrap().state.tooltip_title()
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<SniPixmap> {
        self.shared.lock().unwrap().state.icon_pixmaps()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<SniPixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<SniPixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("valid menu path")
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<SniPixmap>, String, String) {
        let state = self.shared.lock().unwrap().state.clone();
        (
            String::new(),
            Vec::new(),
            state.tooltip_title(),
            state.tooltip_body(),
        )
    }

    #[zbus(property, name = "XAyatanaLabel")]
    fn x_ayatana_label(&self) -> String {
        self.shared.lock().unwrap().state.panel_label()
    }

    #[zbus(property, name = "XAyatanaLabelGuide")]
    fn x_ayatana_label_guide(&self) -> &str {
        XAYATANA_GUIDE
    }

    #[zbus(property, name = "XAyatanaOrderingIndex")]
    fn x_ayatana_ordering_index(&self) -> u32 {
        0
    }

    fn provide_xdg_activation_token(&self, token: String) {
        self.shared.lock().unwrap().pending_activation_token = Some(token);
    }

    fn activate(&self, _x: i32, _y: i32) {
        let (token, events) = {
            let mut guard = self.shared.lock().unwrap();
            (guard.pending_activation_token.take(), guard.events.clone())
        };
        let _ = events.try_send(BackendEvent::PresentWindow {
            activation_token: token,
        });
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.activate(0, 0);
    }

    #[zbus(name = "XAyatanaSecondaryActivate")]
    fn x_ayatana_secondary_activate(&self, _timestamp: u32) {
        self.activate(0, 0);
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        // DBusMenu hosts show the menu directly; ignore here.
    }

    fn scroll(&self, _delta: i32, _orientation: String) {}

    #[zbus(signal)]
    async fn new_icon(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_title(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(ctx: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal, name = "XAyatanaNewLabel")]
    async fn x_ayatana_new_label(
        ctx: &SignalEmitter<'_>,
        label: &str,
        guide: &str,
    ) -> zbus::Result<()>;
}

const MENU_OPEN: i32 = 1;
const MENU_SYNC: i32 = 20;
const MENU_UNIT: i32 = 21;
const MENU_QUIT: i32 = 30;

type MenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn owned_str(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s)).expect("str value")
}

fn owned_bool(b: bool) -> OwnedValue {
    OwnedValue::from(b)
}

fn owned_i32(n: i32) -> OwnedValue {
    OwnedValue::from(n)
}

fn make_item(id: i32, props: HashMap<String, OwnedValue>, children: Vec<MenuNode>) -> MenuNode {
    let wrapped_children = children
        .into_iter()
        .map(|node| OwnedValue::try_from(Value::from(node)).expect("menu child value"))
        .collect();
    (id, props, wrapped_children)
}

fn item_action(id: i32, label: &str, enabled: bool) -> MenuNode {
    let mut p = HashMap::new();
    p.insert("label".to_string(), owned_str(label));
    p.insert("enabled".to_string(), owned_bool(enabled));
    p.insert("visible".to_string(), owned_bool(true));
    make_item(id, p, Vec::new())
}

fn item_info(id: i32, label: &str) -> MenuNode {
    let mut p = HashMap::new();
    p.insert("label".to_string(), owned_str(label));
    p.insert("enabled".to_string(), owned_bool(false));
    p.insert("visible".to_string(), owned_bool(true));
    make_item(id, p, Vec::new())
}

fn item_separator(id: i32) -> MenuNode {
    let mut p = HashMap::new();
    p.insert("type".to_string(), owned_str("separator"));
    p.insert("visible".to_string(), owned_bool(true));
    make_item(id, p, Vec::new())
}

fn item_check(id: i32, label: &str, checked: bool) -> MenuNode {
    let mut p = HashMap::new();
    p.insert("label".to_string(), owned_str(label));
    p.insert("toggle-type".to_string(), owned_str("checkmark"));
    p.insert("toggle-state".to_string(), owned_i32(if checked { 1 } else { 0 }));
    p.insert("enabled".to_string(), owned_bool(true));
    p.insert("visible".to_string(), owned_bool(true));
    make_item(id, p, Vec::new())
}

fn build_menu_tree(state: &TrayState) -> MenuNode {
    let mut children = Vec::new();
    children.push(item_action(MENU_OPEN, "Open H5075 Monitor", true));
    children.push(item_separator(2));

    let status_text = if state.syncing {
        format!("{} · Syncing history…", state.sensor_name)
    } else if !state.bluetooth_powered {
        "Bluetooth is turned off".to_string()
    } else if state.is_live {
        format!("{} · Live BLE", state.sensor_name)
    } else if state.temp_c.is_some() {
        format!("{} · Waiting for beacon", state.sensor_name)
    } else {
        "Scanning for Govee H5075…".to_string()
    };
    children.push(item_info(10, &status_text));

    if let (Some(t), Some(rh)) = (state.temp_c, state.humidity_pct) {
        let psy = Psychrometrics::from_reading(t, rh);
        children.push(item_info(
            11,
            &format!(
                "Temperature: {}  ({})",
                state.temp_unit.format_temp(t),
                state.temp_unit.other().format_temp(t)
            ),
        ));
        children.push(item_info(
            12,
            &format!(
                "Humidity: {:.1}% RH  ·  Dew Point: {}",
                rh,
                state.temp_unit.format_temp(psy.dew_point_c)
            ),
        ));
    }
    if let Some(bat) = state.battery_pct {
        let mut line = format!("Battery: {bat}%");
        if let Some(rssi) = state.rssi {
            line.push_str(&format!("  ·  Signal: {rssi} dBm"));
        }
        children.push(item_info(13, &line));
    }

    children.push(item_separator(19));
    children.push(item_action(
        MENU_SYNC,
        if state.syncing {
            "Syncing History…"
        } else {
            "Retrieve All History"
        },
        !state.syncing && state.bluetooth_powered,
    ));
    children.push(item_check(
        MENU_UNIT,
        "Display in Fahrenheit (°F)",
        state.temp_unit == TempUnit::Fahrenheit,
    ));
    children.push(item_separator(29));
    children.push(item_action(MENU_QUIT, "Quit", true));

    let mut root_props = HashMap::new();
    root_props.insert("children-display".to_string(), owned_str("submenu"));
    make_item(0, root_props, children)
}

fn find_menu_node(node: &MenuNode, target_id: i32) -> Option<&MenuNode> {
    if node.0 == target_id {
        return Some(node);
    }
    for child in &node.2 {
        if let Ok(sub) = MenuNode::try_from(child.clone()) {
            // Note: recursion over cloned subnodes can't return reference; handled by owned lookup below.
            let _ = sub;
        }
    }
    None
}

fn find_menu_props_owned(node: MenuNode, target_id: i32) -> Option<HashMap<String, OwnedValue>> {
    if node.0 == target_id {
        return Some(node.1);
    }
    for child in node.2 {
        if let Ok(sub) = MenuNode::try_from(child) {
            if let Some(found) = find_menu_props_owned(sub, target_id) {
                return Some(found);
            }
        }
    }
    None
}

struct DBusMenuService {
    shared: Arc<Mutex<SharedTray>>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl DBusMenuService {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, MenuNode) {
        let state = self.shared.lock().unwrap().state.clone();
        let tree = build_menu_tree(&state);
        if parent_id == 0 {
            (state.revision, tree)
        } else {
            let _ = find_menu_node(&tree, parent_id);
            (state.revision, tree)
        }
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let state = self.shared.lock().unwrap().state.clone();
        let tree = build_menu_tree(&state);
        ids.into_iter()
            .filter_map(|id| find_menu_props_owned(tree.clone(), id).map(|p| (id, p)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let state = self.shared.lock().unwrap().state.clone();
        let tree = build_menu_tree(&state);
        find_menu_props_owned(tree, id)
            .and_then(|mut p| p.remove(&name))
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("Property {name} not found for {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        if event_id != "clicked" {
            return;
        }
        let (token, events) = {
            let mut guard = self.shared.lock().unwrap();
            (guard.pending_activation_token.take(), guard.events.clone())
        };
        match id {
            MENU_OPEN => {
                let _ = events.try_send(BackendEvent::PresentWindow {
                    activation_token: token,
                });
            }
            MENU_SYNC => {
                let _ = events.try_send(BackendEvent::TraySyncRequested);
            }
            MENU_UNIT => {
                let _ = events.try_send(BackendEvent::TrayToggleUnit);
            }
            MENU_QUIT => {
                let _ = events.try_send(BackendEvent::TrayQuitRequested);
            }
            _ => {}
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, ev, data, ts) in events {
            self.event(id, ev, data, ts);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(ctx: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;
}

async fn register_with_watcher(conn: &Connection) -> bool {
    let Ok(proxy) = Proxy::new(conn, WATCHER_SERVICE, WATCHER_PATH, WATCHER_IFACE).await else {
        return false;
    };
    let Some(unique) = conn.unique_name().map(|n| n.as_str().to_string()) else {
        return false;
    };
    let res: Result<(), _> = proxy.call("RegisterStatusNotifierItem", &(unique,)).await;
    if res.is_ok() {
        return true;
    }
    proxy
        .call::<_, _, ()>("RegisterStatusNotifierItem", &(SNI_PATH,))
        .await
        .is_ok()
}

pub async fn run_tray_service(
    initial: TrayState,
    updates: Receiver<TrayState>,
    events: Sender<BackendEvent>,
) {
    if let Err(err) = run_tray_inner(initial, updates, events.clone()).await {
        eprintln!("System tray disabled: {err:#}");
        let _ = events.send(BackendEvent::TrayAvailable(false)).await;
    }
}

async fn run_tray_inner(
    initial: TrayState,
    updates: Receiver<TrayState>,
    events: Sender<BackendEvent>,
) -> Result<()> {
    let shared = Arc::new(Mutex::new(SharedTray {
        state: initial,
        pending_activation_token: None,
        events: events.clone(),
    }));

    let conn = zbus::connection::Builder::session()?
        .serve_at(
            SNI_PATH,
            StatusNotifierItem {
                shared: shared.clone(),
            },
        )?
        .serve_at(
            MENU_PATH,
            DBusMenuService {
                shared: shared.clone(),
            },
        )?
        .build()
        .await?;

    let registered = register_with_watcher(&conn).await;
    let _ = events.send(BackendEvent::TrayAvailable(registered)).await;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, WATCHER_SERVICE)?
        .build();
    let mut watcher_stream = MessageStream::for_match_rule(rule, &conn, Some(32)).await?;

    let sni_ref = conn
        .object_server()
        .interface::<_, StatusNotifierItem>(SNI_PATH)
        .await?;
    let menu_ref = conn
        .object_server()
        .interface::<_, DBusMenuService>(MENU_PATH)
        .await?;

    loop {
        tokio::select! {
            maybe_state = updates.recv() => {
                let Ok(mut new_state) = maybe_state else {
                    return Ok(());
                };
                let (label, rev) = {
                    let mut guard = shared.lock().unwrap();
                    guard.state.revision = guard.state.revision.wrapping_add(1).max(1);
                    new_state.revision = guard.state.revision;
                    let lbl = new_state.panel_label();
                    let rev = new_state.revision;
                    guard.state = new_state;
                    (lbl, rev)
                };

                let sni_emitter = sni_ref.signal_emitter();
                let _ = StatusNotifierItem::x_ayatana_new_label(sni_emitter, &label, XAYATANA_GUIDE).await;
                let _ = StatusNotifierItem::new_icon(sni_emitter).await;
                let _ = StatusNotifierItem::new_title(sni_emitter).await;
                let _ = StatusNotifierItem::new_tool_tip(sni_emitter).await;
                {
                    let iface = sni_ref.get().await;
                    let _ = iface.x_ayatana_label_changed(sni_emitter).await;
                    let _ = iface.icon_pixmap_changed(sni_emitter).await;
                    let _ = iface.title_changed(sni_emitter).await;
                    let _ = iface.tool_tip_changed(sni_emitter).await;
                }
                let menu_emitter = menu_ref.signal_emitter();
                let _ = DBusMenuService::layout_updated(menu_emitter, rev, 0).await;
            }
            maybe_msg = watcher_stream.next() => {
                if let Some(Ok(msg)) = maybe_msg {
                    if let Ok((_name, _old_owner, new_owner)) = msg.body().deserialize::<(String, String, String)>() {
                        if new_owner.is_empty() {
                            let _ = events.send(BackendEvent::TrayAvailable(false)).await;
                        } else {
                            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                            let ok = register_with_watcher(&conn).await;
                            let _ = events.send(BackendEvent::TrayAvailable(ok)).await;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_layout_has_valid_items_and_signatures() {
        let state = TrayState {
            is_live: true,
            syncing: false,
            bluetooth_powered: true,
            sensor_name: "GVH5075_2B3C".to_string(),
            temp_c: Some(24.3),
            humidity_pct: Some(48.6),
            battery_pct: Some(100),
            rssi: Some(-64),
            temp_unit: TempUnit::Celsius,
            tray_mode: TrayMode::Auto,
            revision: 3,
        };
        assert_eq!(state.panel_label(), " 24.3°C");
        let tree = build_menu_tree(&state);
        assert_eq!(tree.0, 0);
        assert!(tree.2.len() >= 8);

        let mut stale = state.clone();
        stale.is_live = false;
        assert_eq!(stale.panel_label(), "");
    }
}
