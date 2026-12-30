//! Demo client for renderd's retained scene.
//!
//! usage: demo3 [--stall]
//!   --stall   every 10th tick, block for 2 s before committing

mod view;

use log::{info, warn};
use sdk::{Client, ClientError, Patches};
use std::{
    thread,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(500);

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

fn run(client: &mut Client, stall: bool) -> Result<(), ClientError> {
    let mut view = view::View::new();
    let mut patches = Patches::new();
    view.build(&mut patches);
    send(client, &mut patches)?;

    let mut tick = 0u64;
    let mut next = Instant::now() + TICK;
    while client.is_connected() {
        let events = client.wait_events(next.saturating_duration_since(Instant::now()));
        for event in &events {
            view.event(event, &mut patches);
            client.ack(event.seq);
        }
        let due = Instant::now() >= next;
        if due {
            tick += 1;
            if stall && tick % 10 == 0 {
                warn!("tick {tick}: stalling for 2 s; renderd should keep animating");
                thread::sleep(Duration::from_secs(2));
            }
            view.step(tick, &mut patches);
            next = Instant::now() + TICK;
        }
        // the ack goes with a commit, so send one even if it changes nothing
        if due || !events.is_empty() {
            send(client, &mut patches)?;
        }
    }
    Ok(())
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let stall = std::env::args().any(|a| a == "--stall");

    let mut announced = false;
    loop {
        match Client::connect() {
            Ok(mut client) => {
                announced = false;
                info!("attached: session {}", client.session());
                if let Err(e) = run(&mut client, stall) {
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
