use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use async_channel::{Receiver, Sender};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::protocol::{
    build_history_request, build_info_command, decode_advertisement, decode_history_capture,
    parse_version_reply, VerifiedHistory, GOVEE_MFG_ID, OPCODE_FW_VERSION, OPCODE_HW_VERSION,
    UUID_CONTROL, UUID_DATA, UUID_INFO,
};

const BLUEZ_SERVICE: &str = "org.bluez";
const IFACE_OBJ_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const IFACE_PROPS: &str = "org.freedesktop.DBus.Properties";
const IFACE_ADAPTER: &str = "org.bluez.Adapter1";
const IFACE_DEVICE: &str = "org.bluez.Device1";
const IFACE_GATT_CHAR: &str = "org.bluez.GattCharacteristic1";

pub const STALE_AFTER: Duration = Duration::from_secs(60);

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

#[derive(Debug, Clone)]
pub struct LiveReading {
    pub address: String,
    pub name: String,
    pub temp_c: f64,
    pub humidity_pct: f64,
    pub battery_pct: u8,
    pub rssi: Option<i16>,
    pub raw_hex: String,
    pub received_at_utc: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    AdapterState {
        powered: bool,
        #[allow(dead_code)]
        adapter_path: Option<String>,
        message: Option<String>,
    },
    LiveBeacon(LiveReading),
    DeviceInfoUpdated {
        address: String,
        name: Option<String>,
        hardware_version: Option<String>,
        firmware_version: Option<String>,
    },
    SyncStarted {
        #[allow(dead_code)]
        address: String,
        #[allow(dead_code)]
        minutes: u16,
    },
    SyncProgress {
        packets_received: usize,
        stage: String,
    },
    SyncCompleted {
        address: String,
        name: String,
        history: VerifiedHistory,
        hardware_version: Option<String>,
        firmware_version: Option<String>,
    },
    SyncFailed {
        error: String,
    },
    TrayAvailable(bool),
    PresentWindow {
        activation_token: Option<String>,
    },
    TraySyncRequested,
    TrayToggleUnit,
    TrayQuitRequested,
}

#[derive(Debug, Clone)]
pub enum BackendCommand {
    StartHistorySync {
        address: Option<String>,
        minutes: u16,
    },
    CancelHistorySync,
    #[allow(dead_code)]
    RestartScanner,
}

#[derive(Debug, Clone, Default)]
struct CachedDevice {
    name: Option<String>,
    address: Option<String>,
    rssi: Option<i16>,
    connected: bool,
    last_beacon: Option<LiveReading>,
    last_beacon_instant: Option<Instant>,
}

fn extract_str(v: &OwnedValue) -> Option<String> {
    let val: &Value<'_> = v;
    match val {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::Value(inner) => match inner.as_ref() {
            Value::Str(s) => Some(s.as_str().to_string()),
            _ => None,
        },
        _ => None,
    }
}

fn extract_bool(v: &OwnedValue) -> Option<bool> {
    let val: &Value<'_> = v;
    match val {
        Value::Bool(b) => Some(*b),
        Value::Value(inner) => match inner.as_ref() {
            Value::Bool(b) => Some(*b),
            _ => None,
        },
        _ => None,
    }
}

fn extract_i16(v: &OwnedValue) -> Option<i16> {
    let val: &Value<'_> = v;
    match val {
        Value::I16(n) => Some(*n),
        Value::Value(inner) => match inner.as_ref() {
            Value::I16(n) => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

fn extract_bytes_from_value(val: &Value<'_>) -> Option<Vec<u8>> {
    match val {
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr.iter() {
                match item {
                    Value::U8(b) => out.push(*b),
                    Value::Value(inner) => {
                        if let Value::U8(b) = inner.as_ref() {
                            out.push(*b);
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        Value::Value(inner) => extract_bytes_from_value(inner.as_ref()),
        _ => None,
    }
}

fn extract_bytes(v: &OwnedValue) -> Option<Vec<u8>> {
    extract_bytes_from_value(v)
}

pub fn extract_manufacturer_data(v: &OwnedValue, company_id: u16) -> Option<Vec<u8>> {
    let val: &Value<'_> = v;
    let dict = match val {
        Value::Dict(d) => d,
        Value::Value(inner) => match inner.as_ref() {
            Value::Dict(d) => d,
            _ => return None,
        },
        _ => return None,
    };

    for (k, dv) in dict.iter() {
        let key_u16 = match k {
            Value::U16(id) => Some(*id),
            Value::Value(inner) => match inner.as_ref() {
                Value::U16(id) => Some(*id),
                _ => None,
            },
            _ => None,
        };
        if key_u16 == Some(company_id) {
            return extract_bytes_from_value(dv);
        }
    }
    None
}

async fn get_managed_objects(conn: &Connection) -> Result<ManagedObjects> {
    let proxy = Proxy::new(conn, BLUEZ_SERVICE, "/", IFACE_OBJ_MANAGER).await?;
    let objects: ManagedObjects = proxy.call("GetManagedObjects", &()).await?;
    Ok(objects)
}

fn find_powered_adapter(objects: &ManagedObjects) -> Option<(OwnedObjectPath, bool)> {
    let mut fallback: Option<OwnedObjectPath> = None;
    for (path, ifaces) in objects {
        if let Some(props) = ifaces.get(IFACE_ADAPTER) {
            let powered = props
                .get("Powered")
                .and_then(extract_bool)
                .unwrap_or(false);
            if powered {
                return Some((path.clone(), true));
            }
            if fallback.is_none() {
                fallback = Some(path.clone());
            }
        }
    }
    fallback.map(|p| (p, false))
}

async fn start_le_discovery(conn: &Connection, adapter_path: &ObjectPath<'_>) -> Result<()> {
    let adapter = Proxy::new(conn, BLUEZ_SERVICE, adapter_path.clone(), IFACE_ADAPTER).await?;
    let mut filter: HashMap<&str, Value<'_>> = HashMap::new();
    filter.insert("Transport", Value::from("le"));
    filter.insert("DuplicateData", Value::from(true));
    let _: () = adapter
        .call("SetDiscoveryFilter", &(filter,))
        .await
        .context("Failed to set BlueZ discovery filter")?;
    match adapter.call::<_, _, ()>("StartDiscovery", &()).await {
        Ok(()) => Ok(()),
        Err(e) if e.to_string().contains("InProgress") => Ok(()),
        Err(e) => Err(e).context("Failed to start BlueZ BLE discovery"),
    }
}

async fn stop_discovery_quiet(conn: &Connection, adapter_path: &ObjectPath<'_>) {
    if let Ok(adapter) = Proxy::new(conn, BLUEZ_SERVICE, adapter_path.clone(), IFACE_ADAPTER).await {
        let _: Result<(), _> = adapter.call("StopDiscovery", &()).await;
    }
}

pub async fn run_ble_worker(
    events: Sender<BackendEvent>,
    commands: Receiver<BackendCommand>,
    preferred_address: Option<String>,
) {
    let mut retry_delay = Duration::from_secs(2);
    loop {
        match run_ble_session(&events, &commands, preferred_address.clone()).await {
            Ok(()) => return,
            Err(err) => {
                let _ = events
                    .send(BackendEvent::AdapterState {
                        powered: false,
                        adapter_path: None,
                        message: Some(format!("Bluetooth unavailable: {err}")),
                    })
                    .await;
                tokio::select! {
                    _ = tokio::time::sleep(retry_delay) => {}
                    cmd = commands.recv() => {
                        match cmd {
                            Ok(BackendCommand::StartHistorySync { .. }) => {
                                let _ = events.send(BackendEvent::SyncFailed {
                                    error: format!("Bluetooth unavailable: {err}"),
                                }).await;
                            }
                            Ok(BackendCommand::RestartScanner) => {}
                            Ok(BackendCommand::CancelHistorySync) => {}
                            Err(_) => return,
                        }
                    }
                }
                retry_delay = (retry_delay * 2).min(Duration::from_secs(15));
            }
        }
    }
}

async fn run_ble_session(
    events: &Sender<BackendEvent>,
    commands: &Receiver<BackendCommand>,
    mut preferred_address: Option<String>,
) -> Result<()> {
    let conn = Connection::system()
        .await
        .context("Cannot connect to system D-Bus (BlueZ)")?;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BLUEZ_SERVICE)?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, &conn, Some(512)).await?;

    let mut devices: HashMap<String, CachedDevice> = HashMap::new();

    let mut refresh_adapter = |objects: &ManagedObjects| {
        if let Some((path, powered)) = find_powered_adapter(objects) {
            for (obj_path, ifaces) in objects {
                if !obj_path.as_str().starts_with(path.as_str()) {
                    continue;
                }
                if let Some(dev_props) = ifaces.get(IFACE_DEVICE) {
                    let entry = devices.entry(obj_path.to_string()).or_default();
                    if let Some(n) = dev_props.get("Name").and_then(extract_str) {
                        entry.name = Some(n);
                    } else if entry.name.is_none() {
                        if let Some(a) = dev_props.get("Alias").and_then(extract_str) {
                            entry.name = Some(a);
                        }
                    }
                    if let Some(addr) = dev_props.get("Address").and_then(extract_str) {
                        entry.address = Some(addr.to_uppercase());
                    }
                    if let Some(conn_state) = dev_props.get("Connected").and_then(extract_bool) {
                        entry.connected = conn_state;
                    }
                    // Intentionally do NOT emit ManufacturerData from GetManagedObjects(),
                    // because BlueZ caches stale packets from previous scans.
                }
            }
            (Some(path), powered)
        } else {
            (None, false)
        }
    };

    let objects = get_managed_objects(&conn).await?;
    let (mut active_adapter, mut adapter_powered) = refresh_adapter(&objects);

    if let Some(ref apath) = active_adapter {
        if adapter_powered {
            let _ = start_le_discovery(&conn, &apath.as_ref()).await;
            let _ = events
                .send(BackendEvent::AdapterState {
                    powered: true,
                    adapter_path: Some(apath.to_string()),
                    message: None,
                })
                .await;
        } else {
            let _ = events
                .send(BackendEvent::AdapterState {
                    powered: false,
                    adapter_path: Some(apath.to_string()),
                    message: Some("Bluetooth adapter is turned off".to_string()),
                })
                .await;
        }
    } else {
        let _ = events
            .send(BackendEvent::AdapterState {
                powered: false,
                adapter_path: None,
                message: Some("No Bluetooth adapter found".to_string()),
            })
            .await;
    }

    let mut last_seen_h5075_address: Option<String> = preferred_address.clone();
    let mut keepalive_tick = tokio::time::interval(Duration::from_secs(15));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            maybe_msg = stream.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    bail!("BlueZ D-Bus signal stream closed");
                };
                let header = msg.header();
                let Some(iface) = header.interface().map(|i| i.as_str()) else { continue; };
                let Some(member) = header.member().map(|m| m.as_str()) else { continue; };
                let obj_path = header.path().map(|p| p.as_str().to_string()).unwrap_or_default();

                if iface == IFACE_OBJ_MANAGER && member == "InterfacesAdded" {
                    if let Ok((added_path, ifaces)) = msg.body().deserialize::<(OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>)>() {
                        if let Some(adapter_props) = ifaces.get(IFACE_ADAPTER) {
                            let is_pow = adapter_props.get("Powered").and_then(extract_bool).unwrap_or(false);
                            if is_pow {
                                active_adapter = Some(added_path.clone());
                                adapter_powered = true;
                                let _ = start_le_discovery(&conn, &added_path.as_ref()).await;
                                let _ = events.send(BackendEvent::AdapterState {
                                    powered: true,
                                    adapter_path: Some(added_path.to_string()),
                                    message: None,
                                }).await;
                            }
                        }
                        if let Some(dev_props) = ifaces.get(IFACE_DEVICE) {
                            let dev_path_str = added_path.to_string();
                            if let Some(ref apath) = active_adapter {
                                if dev_path_str.starts_with(apath.as_str()) {
                                    if let Some(reading) = process_device_update(
                                        &mut devices,
                                        &dev_path_str,
                                        dev_props,
                                        &[],
                                    ) {
                                        last_seen_h5075_address = Some(reading.address.clone());
                                        let _ = events.send(BackendEvent::LiveBeacon(reading)).await;
                                    }
                                }
                            }
                        }
                    }
                } else if iface == IFACE_OBJ_MANAGER && member == "InterfacesRemoved" {
                    if let Ok((removed_path, ifaces)) = msg.body().deserialize::<(OwnedObjectPath, Vec<String>)>() {
                        if ifaces.iter().any(|s| s == IFACE_DEVICE) {
                            devices.remove(removed_path.as_str());
                        }
                        if ifaces.iter().any(|s| s == IFACE_ADAPTER)
                            && active_adapter.as_ref().map(|p| p.as_str())
                                == Some(removed_path.as_str())
                        {
                            active_adapter = None;
                            adapter_powered = false;
                            let _ = events
                                .send(BackendEvent::AdapterState {
                                    powered: false,
                                    adapter_path: None,
                                    message: Some("Bluetooth adapter disconnected".to_string()),
                                })
                                .await;
                        }
                    }
                } else if iface == IFACE_PROPS && member == "PropertiesChanged" {
                    if let Ok((changed_iface, changed, invalidated)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>() {
                        if changed_iface == IFACE_ADAPTER {
                            if let Some(is_pow) = changed.get("Powered").and_then(extract_bool) {
                                if is_pow && (active_adapter.is_none() || active_adapter.as_ref().map(|p| p.as_str()) == Some(obj_path.as_str())) {
                                    if let Ok(op) = ObjectPath::try_from(obj_path.as_str()) {
                                        active_adapter = Some(op.to_owned().into());
                                        adapter_powered = true;
                                        let _ = start_le_discovery(&conn, &op).await;
                                        let _ = events.send(BackendEvent::AdapterState {
                                            powered: true,
                                            adapter_path: Some(obj_path),
                                            message: None,
                                        }).await;
                                    }
                                } else if !is_pow && active_adapter.as_ref().map(|p| p.as_str()) == Some(obj_path.as_str()) {
                                    adapter_powered = false;
                                    let _ = events.send(BackendEvent::AdapterState {
                                        powered: false,
                                        adapter_path: Some(obj_path),
                                        message: Some("Bluetooth adapter is turned off".to_string()),
                                    }).await;
                                }
                            }
                        } else if changed_iface == IFACE_DEVICE {
                            if let Some(ref apath) = active_adapter {
                                if obj_path.starts_with(apath.as_str()) {
                                    if let Some(reading) = process_device_update(
                                        &mut devices,
                                        &obj_path,
                                        &changed,
                                        &invalidated,
                                    ) {
                                        last_seen_h5075_address = Some(reading.address.clone());
                                        let _ = events.send(BackendEvent::LiveBeacon(reading)).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            maybe_cmd = commands.recv() => {
                let Ok(cmd) = maybe_cmd else {
                    if let Some(ref apath) = active_adapter {
                        stop_discovery_quiet(&conn, &apath.as_ref()).await;
                    }
                    return Ok(());
                };
                match cmd {
                    BackendCommand::RestartScanner => {
                        if let Ok(objs) = get_managed_objects(&conn).await {
                            let (ap, powered) = find_powered_adapter(&objs).unzip();
                            if let (Some(apath), Some(true)) = (ap, powered) {
                                active_adapter = Some(apath.clone());
                                adapter_powered = true;
                                let _ = start_le_discovery(&conn, &apath.as_ref()).await;
                                let _ = events.send(BackendEvent::AdapterState {
                                    powered: true,
                                    adapter_path: Some(apath.to_string()),
                                    message: None,
                                }).await;
                            }
                        }
                    }
                    BackendCommand::CancelHistorySync => {
                        // Nothing syncing right now.
                    }
                    BackendCommand::StartHistorySync { address, minutes } => {
                        if let Some(ref addr) = address {
                            preferred_address = Some(addr.to_uppercase());
                        }
                        let Some(ref apath) = active_adapter else {
                            let _ = events.send(BackendEvent::SyncFailed {
                                error: "No powered Bluetooth adapter found.".to_string(),
                            }).await;
                            continue;
                        };
                        if !adapter_powered {
                            let _ = events.send(BackendEvent::SyncFailed {
                                error: "Turn on Bluetooth and try again.".to_string(),
                            }).await;
                            continue;
                        }

                        let target_addr = address
                            .map(|a| a.to_uppercase())
                            .or_else(|| last_seen_h5075_address.clone())
                            .or_else(|| preferred_address.clone());

                        // Pause passive discovery before connecting (prevents le-connection-abort-by-local).
                        stop_discovery_quiet(&conn, &apath.as_ref()).await;

                        let result = sync_history_and_info(
                            &conn,
                            &apath.as_ref(),
                            target_addr.as_deref(),
                            minutes,
                            events,
                            commands,
                        ).await;

                        match result {
                            Ok((addr, name, history, hw, fw)) => {
                                last_seen_h5075_address = Some(addr.clone());
                                let _ = events.send(BackendEvent::SyncCompleted {
                                    address: addr,
                                    name,
                                    history,
                                    hardware_version: hw,
                                    firmware_version: fw,
                                }).await;
                            }
                            Err(err) => {
                                let _ = events.send(BackendEvent::SyncFailed {
                                    error: format!("{err:#}"),
                                }).await;
                            }
                        }

                        // Always restore passive discovery.
                        if adapter_powered {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                            let _ = start_le_discovery(&conn, &apath.as_ref()).await;
                        }
                    }
                }
            }
            _ = keepalive_tick.tick() => {
                // Ensure BlueZ didn't silently stop discovery (e.g., after suspend/resume).
                if let Some(ref apath) = active_adapter {
                    if adapter_powered {
                        let discovering = Proxy::new(&conn, BLUEZ_SERVICE, apath.as_ref(), IFACE_ADAPTER)
                            .await
                            .ok();
                        if let Some(proxy) = discovering {
                            if let Ok(false) = proxy.get_property::<bool>("Discovering").await {
                                let _ = start_le_discovery(&conn, &apath.as_ref()).await;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn process_device_update(
    devices: &mut HashMap<String, CachedDevice>,
    path: &str,
    changes: &HashMap<String, OwnedValue>,
    invalidated: &[String],
) -> Option<LiveReading> {
    let dev = devices.entry(path.to_string()).or_default();
    for key in invalidated {
        if key == "RSSI" {
            dev.rssi = None;
        }
    }
    if let Some(name) = changes.get("Name").and_then(extract_str) {
        dev.name = Some(name);
    } else if dev.name.is_none() {
        if let Some(alias) = changes.get("Alias").and_then(extract_str) {
            dev.name = Some(alias);
        }
    }
    if let Some(addr) = changes.get("Address").and_then(extract_str) {
        dev.address = Some(addr.to_uppercase());
    }
    if let Some(rssi) = changes.get("RSSI").and_then(extract_i16) {
        dev.rssi = Some(rssi);
    }
    if let Some(conn) = changes.get("Connected").and_then(extract_bool) {
        dev.connected = conn;
    }

    let name = dev.name.clone().unwrap_or_default();
    let address = dev.address.clone()?;
    if !name.contains("H5075") {
        return None;
    }

    // Fresh ManufacturerData packet (company ID 0xEC88)
    if let Some(mfg_val) = changes.get("ManufacturerData") {
        if let Some(payload) = extract_manufacturer_data(mfg_val, GOVEE_MFG_ID) {
            if let Some(decoded) = decode_advertisement(&payload) {
                let reading = LiveReading {
                    address,
                    name,
                    temp_c: decoded.temp_c,
                    humidity_pct: decoded.humidity_pct,
                    battery_pct: decoded.battery_pct,
                    rssi: dev.rssi,
                    raw_hex: decoded.raw_hex,
                    received_at_utc: Utc::now(),
                };
                dev.last_beacon = Some(reading.clone());
                dev.last_beacon_instant = Some(Instant::now());
                return Some(reading);
            }
        }
    }

    // BlueZ suppresses duplicate ManufacturerData when values haven't changed,
    // even with DuplicateData=true on some adapters, while still emitting RSSI updates.
    // Refresh the live timestamp when an already-seen H5075 sends a fresh RSSI update.
    if changes.contains_key("RSSI") {
        if let (Some(mut last), Some(last_inst)) = (dev.last_beacon.clone(), dev.last_beacon_instant) {
            if last_inst.elapsed() < Duration::from_secs(120) {
                last.rssi = dev.rssi;
                last.received_at_utc = Utc::now();
                dev.last_beacon = Some(last.clone());
                dev.last_beacon_instant = Some(Instant::now());
                return Some(last);
            }
        }
    }

    None
}

fn check_cancelled(commands: &Receiver<BackendCommand>) -> bool {
    while let Ok(cmd) = commands.try_recv() {
        if matches!(cmd, BackendCommand::CancelHistorySync) {
            return true;
        }
    }
    false
}

async fn find_target_device(
    conn: &Connection,
    adapter_path: &ObjectPath<'_>,
    preferred_addr: Option<&str>,
    events: &Sender<BackendEvent>,
    commands: &Receiver<BackendCommand>,
) -> Result<(OwnedObjectPath, String, String)> {
    let check_objects = |objs: &ManagedObjects| -> Option<(OwnedObjectPath, String, String)> {
        let mut fallback: Option<(OwnedObjectPath, String, String)> = None;
        for (path, ifaces) in objs {
            if !path.as_str().starts_with(adapter_path.as_str()) {
                continue;
            }
            let Some(props) = ifaces.get(IFACE_DEVICE) else {
                continue;
            };
            let name = props
                .get("Name")
                .and_then(extract_str)
                .or_else(|| props.get("Alias").and_then(extract_str))
                .unwrap_or_default();
            let addr = props
                .get("Address")
                .and_then(extract_str)
                .unwrap_or_default()
                .to_uppercase();
            if !name.contains("H5075") || addr.is_empty() {
                continue;
            }
            let rssi_present = props.get("RSSI").is_some();
            let connected = props.get("Connected").and_then(extract_bool).unwrap_or(false);
            if preferred_addr == Some(addr.as_str()) && (rssi_present || connected) {
                return Some((path.clone(), addr, name));
            }
            if preferred_addr.is_none() && (rssi_present || connected) && fallback.is_none() {
                fallback = Some((path.clone(), addr, name));
            }
        }
        fallback
    };

    let _ = events
        .send(BackendEvent::SyncProgress {
            packets_received: 0,
            stage: match preferred_addr {
                Some(a) => format!("Scanning for {a}…"),
                None => "Scanning for nearby H5075 sensor…".to_string(),
            },
        })
        .await;

    let adapter = Proxy::new(conn, BLUEZ_SERVICE, adapter_path.clone(), IFACE_ADAPTER).await?;
    let mut filter: HashMap<&str, Value<'_>> = HashMap::new();
    filter.insert("Transport", Value::from("le"));
    if let Some(addr) = preferred_addr {
        filter.insert("Pattern", Value::from(addr));
    }
    let _: Result<(), _> = adapter.call("SetDiscoveryFilter", &(filter,)).await;
    let _: Result<(), _> = adapter.call("StartDiscovery", &()).await;

    let deadline = Instant::now() + Duration::from_secs(20);
    let found = loop {
        if check_cancelled(commands) {
            let _: Result<(), _> = adapter.call("StopDiscovery", &()).await;
            bail!("Sync cancelled.");
        }
        let objs = get_managed_objects(conn).await?;
        if let Some(hit) = check_objects(&objs) {
            break hit;
        }
        if Instant::now() >= deadline {
            let _: Result<(), _> = adapter.call("StopDiscovery", &()).await;
            bail!("Sensor not seen nearby. Check range and close any other app connected to it.");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };

    let _: Result<(), _> = adapter.call("StopDiscovery", &()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok(found)
}

async fn write_characteristic(
    conn: &Connection,
    char_path: &ObjectPath<'_>,
    data: &[u8],
) -> Result<()> {
    let proxy = Proxy::new(conn, BLUEZ_SERVICE, char_path.clone(), IFACE_GATT_CHAR).await?;
    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("type", Value::from("request"));
    let payload: Vec<u8> = data.to_vec();
    let _: () = proxy
        .call("WriteValue", &(payload, opts))
        .await
        .context("GATT WriteValue failed")?;
    Ok(())
}

async fn sync_history_and_info(
    conn: &Connection,
    adapter_path: &ObjectPath<'_>,
    preferred_addr: Option<&str>,
    minutes: u16,
    events: &Sender<BackendEvent>,
    commands: &Receiver<BackendCommand>,
) -> Result<(String, String, VerifiedHistory, Option<String>, Option<String>)> {
    let _ = events
        .send(BackendEvent::SyncStarted {
            address: preferred_addr.unwrap_or("H5075").to_string(),
            minutes,
        })
        .await;

    let (dev_path, address, name) =
        find_target_device(conn, adapter_path, preferred_addr, events, commands).await?;

    let dev_proxy = Proxy::new(conn, BLUEZ_SERVICE, dev_path.as_ref(), IFACE_DEVICE).await?;
    let already_connected = dev_proxy
        .get_property::<bool>("Connected")
        .await
        .unwrap_or(false);

    let mut we_connected = false;
    if !already_connected {
        let _ = events
            .send(BackendEvent::SyncProgress {
                packets_received: 0,
                stage: format!("Connecting to {name}…"),
            })
            .await;
        tokio::select! {
            res = tokio::time::timeout(Duration::from_secs(35), dev_proxy.call::<_, _, ()>("Connect", &())) => {
                res.context("Connection timed out")??;
                we_connected = true;
            }
            cmd = commands.recv() => {
                if matches!(cmd, Ok(BackendCommand::CancelHistorySync)) {
                    let _: Result<(), _> = dev_proxy.call("Disconnect", &()).await;
                    bail!("Sync cancelled.");
                }
            }
        }
    }

    // Wrap the connected phase so cleanup always runs.
    let inner_res = run_connected_gatt_sync(
        conn,
        &dev_path,
        &address,
        &name,
        minutes,
        events,
        commands,
    )
    .await;

    if we_connected {
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            dev_proxy.call::<_, _, ()>("Disconnect", &()),
        )
        .await;
    }

    inner_res
}

async fn run_connected_gatt_sync(
    conn: &Connection,
    dev_path: &OwnedObjectPath,
    address: &str,
    name: &str,
    minutes: u16,
    events: &Sender<BackendEvent>,
    commands: &Receiver<BackendCommand>,
) -> Result<(String, String, VerifiedHistory, Option<String>, Option<String>)> {
    let _ = events
        .send(BackendEvent::SyncProgress {
            packets_received: 0,
            stage: "Discovering GATT services…".to_string(),
        })
        .await;

    let dev_proxy = Proxy::new(conn, BLUEZ_SERVICE, dev_path.as_ref(), IFACE_DEVICE).await?;
    let resolve_deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if check_cancelled(commands) {
            bail!("Sync cancelled.");
        }
        if dev_proxy
            .get_property::<bool>("ServicesResolved")
            .await
            .unwrap_or(false)
        {
            break;
        }
        if Instant::now() >= resolve_deadline {
            bail!("GATT service discovery timed out.");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let objects = get_managed_objects(conn).await?;
    let mut char_paths: HashMap<String, OwnedObjectPath> = HashMap::new();
    let prefix = format!("{}/", dev_path.as_str());
    for (path, ifaces) in &objects {
        if !path.as_str().starts_with(&prefix) {
            continue;
        }
        if let Some(gprops) = ifaces.get(IFACE_GATT_CHAR) {
            if let Some(uuid) = gprops.get("UUID").and_then(extract_str) {
                char_paths.insert(uuid.to_lowercase(), path.clone());
            }
        }
    }

    let info_path = char_paths
        .get(UUID_INFO)
        .cloned()
        .context("Missing H5075 info GATT characteristic")?;
    let control_path = char_paths
        .get(UUID_CONTROL)
        .cloned()
        .context("Missing H5075 control GATT characteristic")?;
    let data_path = char_paths
        .get(UUID_DATA)
        .cloned()
        .context("Missing H5075 data GATT characteristic")?;

    // Subscribe to PropertiesChanged BEFORE calling StartNotify so no early reply is missed.
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(BLUEZ_SERVICE)?
        .interface(IFACE_PROPS)?
        .member("PropertiesChanged")?
        .build();
    let mut notify_stream = MessageStream::for_match_rule(rule, conn, Some(4096)).await?;

    let mut started_paths = Vec::new();
    for path in [&info_path, &control_path, &data_path] {
        let p = Proxy::new(conn, BLUEZ_SERVICE, path.as_ref(), IFACE_GATT_CHAR).await?;
        let _: () = p
            .call("StartNotify", &())
            .await
            .context("Failed to enable GATT notifications")?;
        started_paths.push(path.clone());
    }

    let transfer_res = async {
        tokio::time::sleep(Duration::from_millis(500)).await;

        // Read-only hardware & firmware version queries.
        let hw_ver = query_version(
            conn,
            &info_path,
            &mut notify_stream,
            OPCODE_HW_VERSION,
            commands,
        )
        .await;
        let fw_ver = query_version(
            conn,
            &info_path,
            &mut notify_stream,
            OPCODE_FW_VERSION,
            commands,
        )
        .await;

        if hw_ver.is_some() || fw_ver.is_some() {
            let _ = events
                .send(BackendEvent::DeviceInfoUpdated {
                    address: address.to_string(),
                    name: Some(name.to_string()),
                    hardware_version: hw_ver.clone(),
                    firmware_version: fw_ver.clone(),
                })
                .await;
        }

        // Download history with 1 automatic retry if a BLE notification packet is dropped.
        let request = build_history_request(minutes)?;
        let mut last_err = None;
        for attempt in 1..=2 {
            let _ = events
                .send(BackendEvent::SyncProgress {
                    packets_received: 0,
                    stage: if attempt == 1 {
                        format!("Requesting up to {minutes} min of history…")
                    } else {
                        "Packet dropped — retrying history transfer…".to_string()
                    },
                })
                .await;

            match execute_history_transfer(
                conn,
                &control_path,
                &data_path,
                &mut notify_stream,
                &request,
                minutes,
                events,
                commands,
            )
            .await
            {
                Ok(history) => {
                    return Ok((
                        address.to_string(),
                        name.to_string(),
                        history,
                        hw_ver,
                        fw_ver,
                    ));
                }
                Err(err) => {
                    if err.to_string().contains("cancelled") {
                        return Err(err);
                    }
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("History transfer failed")))
    }
    .await;

    for path in started_paths.into_iter().rev() {
        if let Ok(p) = Proxy::new(conn, BLUEZ_SERVICE, path.as_ref(), IFACE_GATT_CHAR).await {
            let _ =
                tokio::time::timeout(Duration::from_secs(3), p.call::<_, _, ()>("StopNotify", &())).await;
        }
    }

    transfer_res
}

async fn query_version(
    conn: &Connection,
    info_path: &OwnedObjectPath,
    stream: &mut MessageStream,
    opcode: u8,
    commands: &Receiver<BackendCommand>,
) -> Option<String> {
    let cmd = build_info_command(opcode);
    write_characteristic(conn, &info_path.as_ref(), &cmd)
        .await
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline {
        if check_cancelled(commands) {
            return None;
        }
        let remain = deadline.saturating_duration_since(Instant::now());
        tokio::select! {
            _ = tokio::time::sleep(remain) => return None,
            maybe_msg = stream.next() => {
                let Some(Ok(msg)) = maybe_msg else { return None; };
                if msg.header().path().map(|p| p.as_str()) != Some(info_path.as_str()) {
                    continue;
                }
                if let Ok((iface, changed, _)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>() {
                    if iface != IFACE_GATT_CHAR {
                        continue;
                    }
                    if let Some(bytes) = changed.get("Value").and_then(extract_bytes) {
                        if let Some(ver) = parse_version_reply(&bytes, opcode) {
                            return Some(ver);
                        }
                    }
                }
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn execute_history_transfer(
    conn: &Connection,
    control_path: &OwnedObjectPath,
    data_path: &OwnedObjectPath,
    stream: &mut MessageStream,
    request: &[u8; 20],
    minutes: u16,
    events: &Sender<BackendEvent>,
    commands: &Receiver<BackendCommand>,
) -> Result<VerifiedHistory> {
    let requested_at = Utc::now();
    // Strictly read-only query; never writes clock, alarm, or calibration.
    write_characteristic(conn, &control_path.as_ref(), request).await?;

    let mut replies: Vec<[u8; 20]> = Vec::new();
    let mut frames: Vec<[u8; 20]> = Vec::new();
    let mut last_event = Instant::now();
    let mut last_progress_sent = 0usize;
    let inactivity_limit = Duration::from_secs(20);

    loop {
        if check_cancelled(commands) {
            bail!("Sync cancelled.");
        }
        let elapsed = last_event.elapsed();
        if elapsed >= inactivity_limit {
            bail!("History transfer stalled after {} packets.", frames.len());
        }
        let wait = (inactivity_limit - elapsed).min(Duration::from_millis(400));
        tokio::select! {
            _ = tokio::time::sleep(wait) => continue,
            cmd = commands.recv() => {
                if matches!(cmd, Ok(BackendCommand::CancelHistorySync)) {
                    bail!("Sync cancelled.");
                }
            }
            maybe_msg = stream.next() => {
                let Some(Ok(msg)) = maybe_msg else {
                    bail!("BlueZ notification stream closed during transfer.");
                };
                let Some(path) = msg.header().path().map(|p| p.as_str().to_string()) else {
                    continue;
                };
                if path != control_path.as_str() && path != data_path.as_str() {
                    continue;
                }
                let Ok((iface, changed, _)) = msg.body().deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>() else {
                    continue;
                };
                if iface != IFACE_GATT_CHAR {
                    continue;
                }
                let Some(bytes) = changed.get("Value").and_then(extract_bytes) else {
                    continue;
                };
                last_event = Instant::now();
                let Ok(packet): Result<[u8; 20], _> = bytes.try_into() else {
                    continue;
                };

                if path == data_path.as_str() {
                    frames.push(packet);
                    if frames.len() - last_progress_sent >= 40 || frames.len() == 1 {
                        last_progress_sent = frames.len();
                        let _ = events.send(BackendEvent::SyncProgress {
                            packets_received: frames.len(),
                            stage: format!("Downloading history… {} readings", frames.len() * 6),
                        }).await;
                    }
                } else if &packet[..2] == b"\x33\x01" || &packet[..2] == b"\xee\x01" {
                    let done = &packet[..2] == b"\xee\x01";
                    replies.push(packet);
                    if done {
                        break;
                    }
                }
            }
        }
    }

    let _ = events
        .send(BackendEvent::SyncProgress {
            packets_received: frames.len(),
            stage: "Verifying checksums & timestamps…".to_string(),
        })
        .await;

    decode_history_capture(requested_at, minutes, &replies, &frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_manufacturer_data_handles_aqv() {
        let payload: Vec<u8> = vec![0x00, 0x03, 0x62, 0x38, 95, 0x00];
        let mut map: HashMap<u16, Value<'_>> = HashMap::new();
        map.insert(GOVEE_MFG_ID, Value::from(payload.clone()));
        let owned = OwnedValue::try_from(Value::from(map)).unwrap();
        let extracted = extract_manufacturer_data(&owned, GOVEE_MFG_ID).unwrap();
        assert_eq!(extracted, payload);
        assert!(extract_manufacturer_data(&owned, 0x1234).is_none());
    }
}
