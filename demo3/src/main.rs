//! Demo client for renderd's retained scene.
//!
//! A scaffold shell around two pages. A timer changes content; behaviours do the rest: drag
//! the wall beside the sidebar, drag cards and tiles to reorder them, hover and click them,
//! right-click a card to close it, press `a` or the button to add one, switch pages with the
//! tabs or space, and toggle an overlay with `o`. On the dashboard, drag widgets: the app
//! computes where the others go. Escape cancels a drag.
//!
//! usage: demo3 [--stall] [--drop-timeout]
//!   --stall          every 10th tick, block for 2 s before committing
//!   --drop-timeout   a dropped widget goes back if the app does not answer within 500 ms

mod behaviors;
mod compact;
mod model;
mod view;

use log::{info, warn};
use sdk::{Client, ClientError, Patches};
use std::{
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(500);
const DROP_TIMEOUT: Duration = Duration::from_millis(500);

/// Push `patches`, waiting while the ring is full. Gives up if renderd goes away.
fn send(client: &mut Client, patches: &mut Patches) -> Result<(), ClientError> {
    while !client.commit(patches)? {
        if !client.is_connected() {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

fn run(client: &mut Client, stall: bool, drop_timeout: Option<Duration>) -> Result<(), ClientError> {
    let mut model = model::Model::new(drop_timeout);
    let mut patches = Patches::new();
    model.build(&mut patches);
    send(client, &mut patches)?;

    let mut tick = 0u64;
    let mut next = Instant::now() + TICK;
    while client.is_connected() {
        let mut events = client.wait_events(next.saturating_duration_since(Instant::now()));
        let intent = client.intent();
        // An intent without a drag follows its drop event, which may have arrived since.
        events.extend(client.events());
        if let Some(intent) = &intent {
            model.dashboard.intent(intent);
        }
        for event in &events {
            model.event(event, &mut patches);
            client.ack(event.seq);
        }
        let dropped = events.iter().any(|e| e.drag.is_some());
        if intent.is_some() || dropped {
            model.dashboard.place(&mut patches, dropped);
        }
        let due = Instant::now() >= next;
        if due {
            tick += 1;
            if stall && tick % 10 == 0 {
                warn!("tick {tick}: stalling for 2 s; renderd should keep animating");
                thread::sleep(Duration::from_secs(2));
            }
            model.step(tick, &mut patches);
            next = Instant::now() + TICK;
        }
        // the ack goes with a commit, so send one even if it changes nothing
        if due || !events.is_empty() || !patches.is_empty() {
            send(client, &mut patches)?;
        }
    }
    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let flag = |name: &str| std::env::args().any(|a| a == name);
    let stall = flag("--stall");
    let drop_timeout = flag("--drop-timeout").then_some(DROP_TIMEOUT);

    let mut announced = false;
    loop {
        match Client::connect() {
            Ok(mut client) => {
                announced = false;
                info!("attached: session {}", client.session());
                if let Err(e) = run(&mut client, stall, drop_timeout) {
                    warn!("session failed: {e:?}");
                }
                if let Some(why) = client.rejection() {
                    warn!("renderd: {why}");
                }
                info!("session ended; re-attaching");
            }
            Err(e) => {
                if !announced {
                    warn!("cannot attach to renderd: {e:?} (retrying)");
                    announced = true;
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
}
