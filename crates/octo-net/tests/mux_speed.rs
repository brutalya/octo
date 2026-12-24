//! Speed of a mux stream over a simulated link (bandwidth, round trip, jitter). The clock is
//! tokio's paused one, so the numbers are repeatable and the tests take no real time.
//! `cargo test -p octo-net --test mux_speed -- --nocapture` prints them.
use octo_net::mux::{MAX_WINDOW, Mux, Stream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

const MB: f64 = 1e6;

#[derive(Clone, Copy)]
struct Link {
    bytes_per_sec: f64,
    rtt_ms: u64,
    /// Extra one-way delay, a different one (up to this) every 50 ms.
    jitter_ms: u64,
}

/// One direction: frames leave one after another at the link's speed (the sender is held back
/// meanwhile) and arrive in order, half a round trip later.
fn wire(l: Link, speed: Arc<AtomicU64>) -> (mpsc::Sender<Vec<u8>>, mpsc::Receiver<Vec<u8>>) {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let (fly_tx, mut fly_rx) = mpsc::unbounded_channel::<(Instant, Vec<u8>)>();
    let (out_tx, out_rx) = mpsc::channel(4096);
    tokio::spawn(async move {
        let start = Instant::now();
        let (mut free, mut last) = (start, start);
        while let Some(f) = rx.recv().await {
            // Timers fire up to 1 ms late: that must not cost the link its speed.
            free = free.max(Instant::now() - Duration::from_millis(2))
                + Duration::from_secs_f64(f.len() as f64 / speed.load(Ordering::Relaxed) as f64);
            sleep_until(free).await;
            let slot = (free - start).as_millis() as u64 / 50;
            let extra = slot.wrapping_mul(7919) % (l.jitter_ms + 1);
            last = last.max(free + Duration::from_millis(l.rtt_ms / 2 + extra));
            if fly_tx.send((last, f)).is_err() {
                return;
            }
        }
    });
    tokio::spawn(async move {
        while let Some((at, f)) = fly_rx.recv().await {
            sleep_until(at).await;
            if out_tx.send(f).await.is_err() {
                return;
            }
        }
    });
    (tx, out_rx)
}

fn pair(l: Link) -> (Mux, Mux) {
    let (a, b, _) = pair_with_speed(l);
    (a, b)
}

/// Also returns the link's bytes per second, to change it on the way.
fn pair_with_speed(l: Link) -> (Mux, Mux, Arc<AtomicU64>) {
    let speed = Arc::new(AtomicU64::new(l.bytes_per_sec as u64));
    let (a_tx, b_rx) = wire(l, speed.clone());
    let (b_tx, a_rx) = wire(l, speed.clone());
    (
        Mux::new(a_tx, a_rx, true),
        Mux::new(b_tx, b_rx, false),
        speed,
    )
}

/// Opens a stream on which `a` sends without end; returns the receiving side.
async fn bulk(a: &Mux, b: &mut Mux) -> Stream {
    let s = a.open().await.unwrap();
    tokio::spawn(async move {
        let piece = vec![7u8; 65_536];
        while s.write(&piece).await.is_ok() {}
    });
    b.accept().await.unwrap()
}

/// Bytes per second of `r` over `secs` seconds.
async fn rate(r: &mut Stream, secs: u64) -> f64 {
    let t0 = Instant::now();
    let mut n = 0usize;
    while t0.elapsed() < Duration::from_secs(secs) {
        n += r.read().await.unwrap().unwrap().len();
    }
    n as f64 / t0.elapsed().as_secs_f64()
}

/// Longest time a small message on its own stream takes while `r` is being read.
async fn worst_message_delay(a: &Mux, b: &mut Mux, bulk: Vec<Stream>) -> Duration {
    let readers: Vec<_> = bulk
        .into_iter()
        .map(|mut r| tokio::spawn(async move { while let Ok(Some(_)) = r.read().await {} }))
        .collect();
    let small = a.open().await.unwrap();
    let t0 = Instant::now();
    small.write(b"x").await.unwrap();
    let mut small_r = b.accept().await.unwrap();
    small_r.read().await.unwrap();
    let mut worst = t0.elapsed();
    for _ in 0..100 {
        let t0 = Instant::now();
        small.write(b"x").await.unwrap();
        small_r.read().await.unwrap();
        worst = worst.max(t0.elapsed());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    readers.iter().for_each(|r| r.abort());
    worst
}

#[tokio::test(start_paused = true)]
async fn speed_follows_the_link_not_the_round_trip() {
    for (rtt_ms, jitter_ms) in [(50, 0), (100, 0), (200, 0), (100, 40)] {
        let l = Link {
            bytes_per_sec: 30.0 * MB,
            rtt_ms,
            jitter_ms,
        };
        let (a, mut b) = pair(l);
        let mut r = bulk(&a, &mut b).await;
        let got = rate(&mut r, 20).await;
        println!(
            "link 30 MB/s, round trip {rtt_ms} ms, jitter {jitter_ms} ms: {:.1} MB/s",
            got / MB
        );
        let possible = l
            .bytes_per_sec
            .min(f64::from(MAX_WINDOW) / (rtt_ms as f64 / 1e3));
        assert!(got > 0.6 * possible, "{:.1} MB/s", got / MB);
    }
}

#[tokio::test(start_paused = true)]
async fn parallel_transfers_do_not_push_each_other_into_the_queue() {
    for mbps in [2.0, 8.0] {
        let (a, mut b) = pair(Link {
            bytes_per_sec: mbps * MB,
            rtt_ms: 60,
            jitter_ms: 0,
        });
        let mut all = Vec::new();
        for _ in 0..3 {
            all.push(bulk(&a, &mut b).await);
        }
        let worst = worst_message_delay(&a, &mut b, all).await;
        println!("link {mbps} MB/s, 3 transfers: a small message waits up to {worst:?}");
        assert!(worst < Duration::from_millis(1500), "{worst:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_link_that_turns_slow_does_not_hold_messages_for_long() {
    let (a, mut b, speed) = pair_with_speed(Link {
        bytes_per_sec: 30.0 * MB,
        rtt_ms: 100,
        jitter_ms: 0,
    });
    let mut r = bulk(&a, &mut b).await;
    rate(&mut r, 10).await;
    speed.store(MB as u64 * 2 / 5, Ordering::Relaxed);
    let first = worst_message_delay(&a, &mut b, vec![r]).await;
    println!("30 to 0.4 MB/s: a small message waits up to {first:?}");
    // One ping may miss its 5 s, the next one must not, or the session would be reset.
    assert!(first < Duration::from_millis(7000), "{first:?}");
}

#[tokio::test(start_paused = true)]
async fn a_transfer_on_a_slow_link_leaves_room_for_small_messages() {
    for mbps in [1.0, 3.0, 8.0] {
        let l = Link {
            bytes_per_sec: mbps * MB,
            rtt_ms: 60,
            jitter_ms: 0,
        };
        let (a, mut b) = pair(l);
        let mut r = bulk(&a, &mut b).await;
        let got = rate(&mut r, 10).await;
        assert!(got > 0.6 * l.bytes_per_sec, "{:.1} MB/s", got / MB);
        let worst = worst_message_delay(&a, &mut b, vec![r]).await;
        println!("link {mbps} MB/s: a small message waits up to {worst:?}");
        assert!(worst < Duration::from_millis(1000), "{worst:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_holds_at_most_one_window() {
    let l = Link {
        bytes_per_sec: 30.0 * MB,
        rtt_ms: 200,
        jitter_ms: 0,
    };
    let (a, mut b) = pair(l);
    let mut r = bulk(&a, &mut b).await;
    rate(&mut r, 10).await;
    // Whatever was granted arrives, then the sender stands still.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut held = 0usize;
    while let Ok(x) = tokio::time::timeout(Duration::from_millis(1), r.read()).await {
        held += x.unwrap().unwrap().len();
    }
    assert!(held <= MAX_WINDOW as usize, "{held}");
    // The other streams of the session are not held up, and this one goes on.
    assert!(rate(&mut r, 10).await > 8.0 * MB);
}
