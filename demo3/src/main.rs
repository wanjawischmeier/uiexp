//! Demo client for renderd's retained scene.
//!
//! A scaffold shell around two pages. A timer changes content; behaviours do the rest: drag
//! the wall beside the sidebar, drag cards and tiles to reorder them, hover and click them,
//! right-click a card to close it, press `a` or the button to add one, switch pages with the
//! tabs or space, and toggle an overlay with `o`. On the dashboard, drag widgets: the app
//! computes where the others go. Escape cancels a drag.
//!
//! usage: demo3 [--stall] [--drop-timeout] [--keep-open | --ignore-close] [--stress | --small]
//!   --stall          every 10th tick, block for 2 s before committing
//!   --drop-timeout   a dropped widget goes back if the app does not answer within 500 ms
//!   --keep-open      refuse to close the window
//!   --ignore-close   don't even answer: after 2 s, a second click disconnects the app
//!   --stress         instead of all that, a page that fills the caps; `o` toggles large
//!                    overlapping boxes
//!   --small          likewise, a window with little in it

mod behaviors;
mod compact;
mod model;
mod small;
mod stress;
mod view;

use log::{info, warn};
use sdk::{Client, ClientError, Event, Intent, Patches};
use std::{
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(500);
const DROP_TIMEOUT: Duration = Duration::from_millis(500);

/// What an app shows, and how it reacts.
trait Demo {
    fn build(&mut self, p: &mut Patches);
    fn event(&mut self, event: &Event, p: &mut Patches);
    /// Every `TICK`.
    fn step(&mut self, tick: u64, p: &mut Patches);
    fn intent(&mut self, _intent: &Intent) {}
    /// After new intents and drops.
    fn place(&mut self, _p: &mut Patches, _dropped: bool) {}
}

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

/// What to do if the user wants to close the window.
#[derive(Clone, Copy, PartialEq)]
enum OnClose {
    Close,
    Refuse,
    Ignore,
}

fn run(client: &mut Client, demo: &mut dyn Demo, title: &str, stall: bool, on_close: OnClose) -> Result<(), ClientError> {
    let mut patches = Patches::new();
    patches.title(title);
    demo.build(&mut patches);
    send(client, &mut patches)?;

    let mut tick = 0u64;
    let mut next = Instant::now() + TICK;
    while client.is_connected() {
        let mut events = client.wait_events(next.saturating_duration_since(Instant::now()));
        if client.close_requested() {
            match on_close {
                OnClose::Close => return Ok(()),
                OnClose::Refuse => {
                    info!("asked to close the window; refusing");
                    client.refuse_close();
                }
                OnClose::Ignore => {}
            }
        }
        let intent = client.intent();
        // An intent without a drag follows its drop event, which may have arrived since.
        events.extend(client.events());
        if let Some(intent) = &intent {
            demo.intent(intent);
        }
        for event in &events {
            demo.event(event, &mut patches);
            client.ack(event.seq);
        }
        let dropped = events.iter().any(|e| e.drag.is_some());
        if intent.is_some() || dropped {
            demo.place(&mut patches, dropped);
        }
        let due = Instant::now() >= next;
        if due {
            tick += 1;
            if stall && tick % 10 == 0 {
                warn!("tick {tick}: stalling for 2 s; renderd should keep animating");
                thread::sleep(Duration::from_secs(2));
            }
            demo.step(tick, &mut patches);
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
    let (stress, small) = (flag("--stress"), flag("--small"));
    let drop_timeout = flag("--drop-timeout").then_some(DROP_TIMEOUT);

    let on_close = match (flag("--keep-open"), flag("--ignore-close")) {
        (true, _) => OnClose::Refuse,
        (_, true) => OnClose::Ignore,
        _ => OnClose::Close,
    };
    let name = if stress { "demo3 stress" } else if small { "demo3 small" } else { "demo3" };

    let mut announced = false;
    loop {
        match Client::connect() {
            Ok(mut client) => {
                announced = false;
                info!("attached: session {}", client.session());
                let mut demo: Box<dyn Demo> = if stress {
                    Box::new(stress::Stress)
                } else if small {
                    Box::new(small::Small)
                } else {
                    Box::new(model::Model::new(drop_timeout))
                };
                let title = format!("{name} #{}", client.session());
                if let Err(e) = run(&mut client, &mut *demo, &title, stall, on_close) {
                    warn!("session failed: {e:?}");
                }
                if let Some(why) = client.rejection() {
                    warn!("renderd: {why}");
                }
                if client.close_requested() {
                    info!("the window was closed");
                    return;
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
