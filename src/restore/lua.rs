//! Single-pass restore for Hyprland's Lua config manager.
//!
//! Instead of driving the compositor with one `hyprctl dispatch` per step (and
//! polling `hyprctl clients` between steps), the whole plan is rendered as one
//! Lua script and evaluated inside Hyprland with `hyprctl eval`. The compositor
//! applies it within a single event: nothing in between is rendered, the focus
//! and the visible workspace never change, and there is nothing to wait for.
//!
//! Windows that have to be launched are started with exec rules, so cooperative
//! apps open directly on their workspace, and are then picked up from the
//! `openwindow` event of the event socket instead of a polling loop.

use super::{launched_window_matches, plan_groups, resolve_launch, workspace_label};
use crate::ipc::{self, HyprClient, SessionSnapshot};
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt::Write as _;
use std::thread;
use std::time::{Duration, Instant};

/// The in-compositor part of the restore (see the file for the protocol).
const RESTORE_LUA: &str = include_str!("restore.lua");

/// First id of the scratch workspaces used to assemble groups on Hyprland
/// builds that cannot add a window to a group directly.
const SCRATCH_WORKSPACE_BASE: i32 = 90111;

/// How long to wait for launched windows to show up.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Restore `snapshot` using the Lua engine.
///
/// Returns an error only when the engine could not be used at all (the caller
/// then falls back to the dispatcher-based restore). Problems with individual
/// windows are reported as warnings.
pub fn restore_session(snapshot: &SessionSnapshot) -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let current = ipc::capture_state()?;
    let baseline: HashSet<String> = current.clients.iter().map(|c| c.address.clone()).collect();
    let original_workspace = ipc::get_active_workspace().ok().map(|ws| ws.id);
    let group_on_move = ipc::get_group_on_movetoworkspace();

    // saved (old) address -> current real address of the restored window.
    let mut addr_map: HashMap<String, String> = HashMap::new();
    let mut available = current.clients;
    let mut missing: Vec<&HyprClient> = Vec::new();
    for saved in &snapshot.clients {
        match available
            .iter()
            .position(|c| launched_window_matches(c, saved))
        {
            Some(index) => {
                let live = available.remove(index);
                addr_map.insert(saved.address.clone(), live.address);
            }
            None => missing.push(saved),
        }
    }

    println!(
        "Placing {} already-open window(s) in one pass...",
        addr_map.len()
    );
    // The first pass decides whether this engine works here at all.
    apply(snapshot, &addr_map, group_on_move)?;
    println!("   ✓ done in {} ms", started.elapsed().as_millis());

    if missing.is_empty() {
        println!("Nothing to launch — every saved window was already open.");
    } else {
        println!("Launching {} missing window(s)...", missing.len());
        // Subscribe before launching so no `openwindow` event is missed.
        let mut events = ipc::EventStream::connect().ok();
        if let Err(e) = launch(&missing) {
            eprintln!("   ⚠️ {}", e);
        }
        place_launched(
            snapshot,
            &missing,
            &baseline,
            &mut addr_map,
            group_on_move,
            events.as_mut(),
        )?;
    }

    // Nothing above changes the visible workspace, but a launched app may have
    // grabbed the focus: go back to where we started if so.
    if let Some(original) = original_workspace {
        if ipc::get_active_workspace().ok().map(|ws| ws.id) != Some(original) {
            let _ = ipc::focus_workspace(original);
        }
    }

    Ok(())
}

/// Run the restore script for every window that currently has a live match.
/// The script only touches what is not yet right, so it is safe to re-run.
fn apply(
    snapshot: &SessionSnapshot,
    addr_map: &HashMap<String, String>,
    group_on_move: bool,
) -> Result<(), Box<dyn Error>> {
    let script = build_restore_script(snapshot, addr_map, group_on_move);
    // The compositor aborts an eval that runs for too long. The script is
    // idempotent, so a second run just continues where the first one stopped.
    let mut result = ipc::eval(&script);
    if matches!(&result, Err(e) if is_timeout(e)) {
        result = ipc::eval(&script);
    }
    match result {
        Ok(()) => Ok(()),
        // Raised by the script itself: it ran to the end, some steps failed.
        Err(e) if e.contains("hyprdrover:") => {
            eprintln!("   ⚠️ {}", e);
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn is_timeout(error: &str) -> bool {
    let lower = error.to_lowercase();
    lower.contains("timeout") || lower.contains("timed out") || lower.contains("time limit")
}

/// Start every missing window with one eval. Exec rules place the windows of
/// apps that keep the spawned PID directly on their workspace; the others are
/// fixed up by `place_launched`.
fn launch(missing: &[&HyprClient]) -> Result<(), Box<dyn Error>> {
    for saved in missing {
        println!(
            "   ⤷ {} → {}",
            resolve_launch(saved).join(" "),
            workspace_label(&saved.workspace)
        );
    }
    let _ = std::process::Command::new("notify-send")
        .arg("Restoring Session")
        .arg(format!("Launching {} window(s)...", missing.len()))
        .spawn();

    ipc::eval(&build_launch_script(missing)).map_err(|e| format!("launch failed: {}", e).into())
}

/// Wait for the launched windows and place each batch as it appears.
fn place_launched(
    snapshot: &SessionSnapshot,
    missing: &[&HyprClient],
    baseline: &HashSet<String>,
    addr_map: &mut HashMap<String, String>,
    group_on_move: bool,
    mut events: Option<&mut ipc::EventStream>,
) -> Result<(), Box<dyn Error>> {
    let mut pending: Vec<&HyprClient> = missing.to_vec();
    let mut used: HashSet<String> = addr_map.values().cloned().collect();
    let start = Instant::now();

    while !pending.is_empty() && start.elapsed() < LAUNCH_TIMEOUT {
        match events.as_deref_mut() {
            // Wake up on `openwindow`; the 1 s cap also catches windows that
            // only get their class after they open.
            Some(stream) => {
                stream.wait_for_open(Duration::from_secs(1));
            }
            None => thread::sleep(Duration::from_millis(250)),
        }

        let state = ipc::capture_state()?;
        let mut matched = false;
        for client in &state.clients {
            if baseline.contains(&client.address) || used.contains(&client.address) {
                continue;
            }
            if let Some(pos) = pending
                .iter()
                .position(|saved| launched_window_matches(client, saved))
            {
                let saved = pending.remove(pos);
                println!(
                    "   ✓ {} opened after {} ms",
                    client.class,
                    start.elapsed().as_millis()
                );
                addr_map.insert(saved.address.clone(), client.address.clone());
                used.insert(client.address.clone());
                matched = true;
            }
        }
        if matched {
            if let Err(e) = apply(snapshot, addr_map, group_on_move) {
                eprintln!("   ⚠️ {}", e);
            }
        }
    }

    for saved in &pending {
        eprintln!(
            "   ⚠️ Gave up waiting for {} to appear (it may still open later)",
            saved.class
        );
    }
    Ok(())
}

/// Render the plan (`local D = {...}`) followed by the restore script.
fn build_restore_script(
    snapshot: &SessionSnapshot,
    addr_map: &HashMap<String, String>,
    group_on_move: bool,
) -> String {
    let groups = plan_groups(&snapshot.clients);
    let grouped: HashSet<&str> = groups
        .iter()
        .flatten()
        .map(|c| c.address.as_str())
        .collect();

    let mut s = String::with_capacity(RESTORE_LUA.len() + 256 * snapshot.clients.len());
    let _ = writeln!(s, "local D = {{");
    let _ = writeln!(s, "  gom = {},", group_on_move);
    let _ = writeln!(s, "  tmp = {},", SCRATCH_WORKSPACE_BASE);
    let _ = writeln!(s, "  wins = {{");
    for saved in &snapshot.clients {
        let Some(live) = addr_map.get(&saved.address) else {
            continue;
        };
        let target = if saved.workspace.id < 0 {
            lua_string(&saved.workspace.name)
        } else {
            saved.workspace.id.to_string()
        };
        let _ = writeln!(
            s,
            "    {{ a = {}, ws = {}, id = {}, name = {}, fl = {}, x = {}, y = {}, w = {}, h = {}, g = {} }},",
            lua_string(live),
            target,
            saved.workspace.id,
            lua_string(&saved.workspace.name),
            saved.floating,
            saved.at[0],
            saved.at[1],
            saved.size[0],
            saved.size[1],
            grouped.contains(saved.address.as_str()),
        );
    }
    let _ = writeln!(s, "  }},");
    let _ = writeln!(s, "  groups = {{");
    for group in &groups {
        let members: Vec<String> = group
            .iter()
            .filter_map(|c| addr_map.get(&c.address))
            .map(|a| lua_string(a))
            .collect();
        if members.len() >= 2 {
            let _ = writeln!(s, "    {{ {} }},", members.join(", "));
        }
    }
    let _ = writeln!(s, "  }},");
    let _ = writeln!(s, "}}");
    s.push_str(RESTORE_LUA);
    s
}

/// Render the script that starts every missing window.
fn build_launch_script(missing: &[&HyprClient]) -> String {
    let mut s = String::from("local errs = {}\nlocal L = {\n");
    for saved in missing {
        let target = if saved.workspace.id < 0 {
            saved.workspace.name.clone()
        } else {
            saved.workspace.id.to_string()
        };
        let _ = writeln!(
            s,
            "  {{ cmd = {}, ws = {}, fl = {}, x = {}, y = {}, w = {}, h = {} }},",
            lua_string(&resolve_launch(saved).join(" ")),
            lua_string(&format!("{} silent", target)),
            saved.floating,
            saved.at[0],
            saved.at[1],
            saved.size[0],
            saved.size[1],
        );
    }
    s.push_str(
        r#"}
local function start(cmd, rules)
    local ok, r = pcall(function() return hl.dispatch(hl.dsp.exec_cmd(cmd, rules)) end)
    return ok and not (type(r) == "table" and r.ok == false), r
end
for _, l in ipairs(L) do
    -- "barred": don't let auto_group pull the new window into the focused group.
    local rules = { workspace = l.ws, group = "barred" }
    if l.fl then
        rules.float = true
        rules.move = { l.x, l.y }
        rules.size = { l.w, l.h }
    end
    if not start(l.cmd, rules) then
        -- Rules rejected by this Hyprland build: launch plain, placement fixes it.
        local ok, r = start(l.cmd, nil)
        if not ok then
            errs[#errs + 1] = l.cmd .. ": " .. tostring(type(r) == "table" and r.error or r)
        end
    end
end
if #errs > 0 then
    error("hyprdrover: " .. table.concat(errs, " | "), 0)
end
"#,
    );
    s
}

/// Quote a string as a Lua string literal.
fn lua_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for b in value.bytes() {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            // Decimal escapes are always 3 digits, so a following digit can't
            // be read as part of them. Bytes >= 0x80 keep UTF-8 intact.
            0x00..=0x1f | 0x7f..=0xff => {
                let _ = write!(out, "\\{:03}", b);
            }
            _ => out.push(b as char),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::HyprWorkspaceRef;

    fn client(address: &str, class: &str, ws: i32, ws_name: &str) -> HyprClient {
        HyprClient {
            address: address.into(),
            at: [10, 20],
            size: [300, 400],
            workspace: HyprWorkspaceRef {
                id: ws,
                name: ws_name.into(),
            },
            class: class.into(),
            title: String::new(),
            initial_class: class.into(),
            initial_title: String::new(),
            floating: false,
            pinned: false,
            monitor: 0,
            fullscreen: 0,
            xwayland: false,
            pid: 1,
            command: Some(vec![class.to_string()]),
            exe_path: None,
            grouped: vec![],
            flatpak: None,
        }
    }

    fn snapshot(clients: Vec<HyprClient>) -> SessionSnapshot {
        SessionSnapshot {
            clients,
            workspaces: vec![],
            monitors: vec![],
        }
    }

    #[test]
    fn lua_string_escapes() {
        assert_eq!(lua_string("plain"), "\"plain\"");
        assert_eq!(lua_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(lua_string("l1\nl2"), "\"l1\\nl2\"");
        assert_eq!(lua_string("\t1"), "\"\\0091\"");
        assert_eq!(lua_string("ñ"), "\"\\195\\177\"");
    }

    #[test]
    fn restore_script_lists_only_live_windows() {
        let mut a = client("0xa", "kitty", 3, "3");
        let mut b = client("0xb", "kitty", 3, "3");
        a.grouped = vec!["0xa".into(), "0xb".into()];
        b.grouped = a.grouped.clone();
        let c = client("0xc", "spotify", -98, "special:magic");
        let d = client("0xd", "gone", 1, "1");
        let snap = snapshot(vec![a, b, c, d]);

        let mut map = HashMap::new();
        map.insert("0xa".to_string(), "0x1a".to_string());
        map.insert("0xb".to_string(), "0x1b".to_string());
        map.insert("0xc".to_string(), "0x1c".to_string());

        let script = build_restore_script(&snap, &map, true);
        assert!(script.starts_with("local D = {\n  gom = true,\n"));
        assert!(script.contains(
            "{ a = \"0x1a\", ws = 3, id = 3, name = \"3\", fl = false, x = 10, y = 20, w = 300, h = 400, g = true },"
        ));
        assert!(script.contains(
            "{ a = \"0x1c\", ws = \"special:magic\", id = -98, name = \"special:magic\", fl = false, x = 10, y = 20, w = 300, h = 400, g = false },"
        ));
        assert!(script.contains("    { \"0x1a\", \"0x1b\" },"));
        // Saved addresses and unmatched windows never reach the script.
        assert!(!script.contains("\"0xa\""));
        assert!(!script.contains("0xd"));
        assert!(script.ends_with(RESTORE_LUA));
    }

    #[test]
    fn group_with_one_live_member_is_not_planned() {
        let mut a = client("0xa", "kitty", 3, "3");
        let mut b = client("0xb", "kitty", 3, "3");
        a.grouped = vec!["0xa".into(), "0xb".into()];
        b.grouped = a.grouped.clone();
        let snap = snapshot(vec![a, b]);

        let mut map = HashMap::new();
        map.insert("0xa".to_string(), "0x1a".to_string());

        let script = build_restore_script(&snap, &map, false);
        assert!(script.contains("  groups = {\n  },"));
    }

    #[test]
    fn launch_script_targets_workspace_silently() {
        let mut floating = client("0xa", "kitty", 2, "2");
        floating.floating = true;
        let special = client("0xb", "spotify", -98, "special:magic");
        let script = build_launch_script(&[&floating, &special]);
        assert!(script.contains(
            "{ cmd = \"kitty\", ws = \"2 silent\", fl = true, x = 10, y = 20, w = 300, h = 400 },"
        ));
        assert!(script.contains("ws = \"special:magic silent\""));
    }
}
