//! Processor: consumes raw telemetry from JetStream, map-matches it with Valhalla,
//! and turns it into road-section speeds, live traffic state and discovered roads.

mod index;
mod jobs;
mod matcher;
mod reputation;
mod store;
mod trip;

use anyhow::Result;
use async_nats::jetstream::{self, consumer::pull, stream, AckKind};
use futures::StreamExt;
use prost::Message;
use rp_common::{anon_key, env_or, env_parse, STREAM_TELEMETRY, SUBJECT_TELEMETRY};
use rp_proto::TelemetryBatch;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Trips with no upload for this long are closed.
const TRIP_IDLE_MS: i64 = 10 * 60 * 1000;

struct Ctx {
    store: store::Store,
    matcher: matcher::Matcher,
    salt: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    rp_common::init_tracing();
    let db_url = env_or("DATABASE_URL", "postgres://roadpulse:roadpulse@localhost:5433/roadpulse");
    let nats_url = env_or("NATS_URL", "nats://localhost:4222");
    let valkey_url = env_or("VALKEY_URL", "redis://localhost:6379");
    let valhalla_url = env_or("VALHALLA_URL", "http://localhost:8002");
    let workers: usize = env_parse("WORKERS", 16);
    let salt = env_or("HASH_SALT", "dev-only-change-me");

    let pool = sqlx::postgres::PgPoolOptions::new().max_connections(workers as u32 + 4).connect(&db_url).await?;
    let valkey = redis::aio::ConnectionManager::new(redis::Client::open(valkey_url)?).await?;
    let nc = async_nats::ConnectOptions::new().retry_on_initial_connect().connect(&nats_url).await?;

    let t0 = std::time::Instant::now();
    let index = Arc::new(index::SectionIndex::load(&pool).await?);
    info!(sections = index.len(), secs = t0.elapsed().as_secs(), "road section index loaded");

    let js = jetstream::new(nc.clone());
    let stream = js
        .get_or_create_stream(stream::Config {
            name: STREAM_TELEMETRY.into(),
            subjects: vec![format!("{SUBJECT_TELEMETRY}.>")],
            storage: stream::StorageType::File,
            max_age: Duration::from_secs(24 * 3600),
            duplicate_window: Duration::from_secs(10 * 60),
            ..Default::default()
        })
        .await?;
    let consumer = stream
        .get_or_create_consumer(
            "processor",
            pull::Config {
                durable_name: Some("processor".into()),
                filter_subject: format!("{SUBJECT_TELEMETRY}.>"),
                ack_wait: Duration::from_secs(120),
                max_ack_pending: 8192,
                ..Default::default()
            },
        )
        .await?;

    let ctx = Arc::new(Ctx {
        store: store::Store::new(pool.clone(), valkey.clone(), nc.clone(), index.clone()),
        matcher: matcher::Matcher::new(&valhalla_url),
        salt,
    });

    let flusher = ctx.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(10));
        loop {
            tick.tick().await;
            if let Err(e) = flusher.store.flush_activity().await {
                warn!(error = %e, "flushing activity counters failed");
            }
        }
    });

    tokio::spawn(jobs::run(pool.clone(), valkey.clone(), Duration::from_secs(env_parse("JOB_INTERVAL_SECS", 60))));

    // Each trip is always handled by the same worker, so its state needs no locking.
    let mut senders = Vec::with_capacity(workers);
    for _ in 0..workers {
        let (tx, rx) = mpsc::channel::<(jetstream::Message, TelemetryBatch)>(256);
        senders.push(tx);
        tokio::spawn(worker(ctx.clone(), rx));
    }

    let mut messages = consumer.messages().await?;
    info!(workers, "processing telemetry");
    while let Some(msg) = messages.next().await {
        let msg = match msg {
            Ok(m) => m,
            Err(e) => {
                warn!(error = %e, "consumer error");
                continue;
            }
        };
        match TelemetryBatch::decode(&msg.payload[..]) {
            Ok(batch) => {
                let w = (xxhash_route(&batch.trip_id) % workers as u64) as usize;
                if senders[w].send((msg, batch)).await.is_err() {
                    break;
                }
            }
            Err(_) => {
                let _ = msg.ack_with(AckKind::Term).await; // corrupt, never retry
            }
        }
    }
    Ok(())
}

fn xxhash_route(s: &str) -> u64 {
    // Same hash family as ingest sharding, different purpose; any stable hash works.
    s.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

async fn worker(ctx: Arc<Ctx>, mut rx: mpsc::Receiver<(jetstream::Message, TelemetryBatch)>) {
    let mut trips: HashMap<String, trip::TripState> = HashMap::new();
    let mut sweep = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            item = rx.recv() => {
                let Some((msg, batch)) = item else { break };
                match handle(&ctx, &mut trips, batch).await {
                    Ok(()) => { let _ = msg.ack().await; }
                    Err(e) => {
                        warn!(error = %e, "batch failed, will retry");
                        let _ = msg.ack_with(AckKind::Nak(Some(Duration::from_secs(5)))).await;
                    }
                }
            }
            _ = sweep.tick() => {
                let now = chrono::Utc::now().timestamp_millis();
                let idle: Vec<String> = trips.iter().filter(|(_, t)| now - t.last_batch_ms > TRIP_IDLE_MS).map(|(k, _)| k.clone()).collect();
                for k in idle {
                    if let Some(mut t) = trips.remove(&k) {
                        let mut out = t.finish();
                        out.vehicle = t.vehicle;
                        match ctx.store.write(t.device_key, t.trip_key, false, now, &out, t.standing).await {
                            Ok(jam) => {
                                t.congested += jam.congested;
                                t.filtering += jam.filtering;
                                close_trip(&ctx, &t).await;
                            }
                            Err(e) => warn!(error = %e, "flushing idle trip failed"),
                        }
                    }
                }
            }
        }
    }
}

async fn handle(ctx: &Ctx, trips: &mut HashMap<String, trip::TripState>, batch: TelemetryBatch) -> Result<()> {
    let now = chrono::Utc::now().timestamp_millis();
    let fixes = batch.abs_fixes();
    let day_ms = fixes.first().map(|f| f.t_ms).unwrap_or(now);
    let new_trip = !trips.contains_key(&batch.trip_id);
    let state = trips.entry(batch.trip_id.clone()).or_insert_with(|| {
        trip::TripState::new(anon_key(&ctx.salt, &batch.device_id), anon_key(&ctx.salt, &batch.trip_id), now)
    });
    state.last_batch_ms = now;
    if new_trip {
        state.standing = match ctx.store.standing(state.device_key).await {
            Ok(s) => s,
            Err(e) => {
                warn!(error = %e, "reading device reputation failed; treating as new");
                Default::default()
            }
        };
    }
    if batch.vehicle != 0 {
        state.vehicle = batch.vehicle as i16;
    }
    if let Some(c) = &batch.vehicle_check {
        state.lean = Some(trip::LeanEvidence { turns: c.turns, ratio_pct: c.lean_ratio_pct, driver_confirmed: c.driver_confirmed });
    }

    let ready = state.admit(fixes, batch.trip_end, batch.trimmed_on_device);
    let mut out = trip::Outputs::default();
    if !ready.is_empty() {
        let ctx_fix = state.context();
        let mut window = Vec::with_capacity(ready.len() + 1);
        window.extend(ctx_fix);
        window.extend(ready);
        let matched = match_with_retry(&ctx.matcher, &window).await?;
        out = state.process(&window, &matched, ctx_fix.is_some(), &ctx.store.index);
    }
    let (dk, tk, standing) = (state.device_key, state.trip_key, state.standing);
    out.vehicle = state.vehicle;
    if batch.trip_end {
        let fin = state.finish();
        out.obs.extend(fin.obs);
        out.fragments.extend(fin.fragments);
    }
    keep_real_connectors(&ctx.matcher, &mut out.fragments).await;
    // The trip state has already advanced, so retry the write here rather than
    // redelivering the batch (a redelivered batch would be seen as old and skipped).
    let mut delay = Duration::from_millis(100);
    for attempt in 0..5 {
        match ctx.store.write(dk, tk, new_trip && batch.seq == 0, day_ms, &out, standing).await {
            Ok(jam) => {
                if let Some(state) = trips.get_mut(&batch.trip_id) {
                    state.congested += jam.congested;
                    state.filtering += jam.filtering;
                }
                if batch.trip_end {
                    if let Some(state) = trips.remove(&batch.trip_id) {
                        close_trip(ctx, &state).await;
                    }
                }
                return Ok(());
            }
            Err(e) if attempt < 4 => {
                warn!(error = %e, attempt, "write failed, retrying");
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// The trip is over: check that it moved like the vehicle the driver chose, and update the
/// phone's reputation from how its readings compared with other trips.
async fn close_trip(ctx: &Ctx, t: &trip::TripState) {
    let verdict = t.verdict();
    let mismatch = matches!(verdict, trip::Verdict::Mismatch(_));
    // Compared before unlabelling: with its own kind of vehicle, unless that's in doubt.
    let evidence = match t.obs_span {
        Some(span) => ctx.store.trip_evidence(t.trip_key, span, if mismatch { 0 } else { t.vehicle }).await,
        None => Ok(Default::default()),
    };
    if let trip::Verdict::Mismatch(reason) = verdict {
        info!(
            vehicle = t.vehicle, reason, lean = ?t.lean, congested = t.congested, filtering = t.filtering,
            peak_kmh = t.peak_kmh().round(), "vehicle choice doesn't fit the trip; kept out of per-vehicle figures"
        );
        if let Err(e) = ctx.store.unlabel_trip(t.trip_key, t.obs_span).await {
            warn!(error = %e, "unlabelling trip failed");
        }
    }
    if t.walking_dropped > 0 {
        info!(sections = t.walking_dropped, "dropped readings taken on foot");
    }
    match evidence {
        Ok(mut ev) => {
            ev.vehicle_mismatch = mismatch;
            match ctx.store.record_trip(t.device_key, &ev).await {
                Ok((before, after)) => {
                    if after.blocked && !before.blocked {
                        info!(?ev, trust = ?after, "phone's trips keep disagreeing with others; ignoring it until they agree again");
                    } else if before.blocked && !after.blocked {
                        info!(trust = ?after, "phone agrees with others again; trusted again");
                    }
                }
                Err(e) => warn!(error = %e, "updating device reputation failed"),
            }
        }
        Err(e) => warn!(error = %e, "comparing trip with others failed"),
    }
}

/// A short off-road stretch between two different roads is a missing link only if the known
/// network's own way between its ends is much longer. Otherwise it is GPS noise at a junction.
async fn keep_real_connectors(m: &matcher::Matcher, fragments: &mut Vec<trip::Fragment>) {
    let mut keep = Vec::with_capacity(fragments.len());
    for f in fragments.drain(..) {
        if !f.connector {
            keep.push(f);
            continue;
        }
        let (a, b) = (f.coords[0], f.coords[f.coords.len() - 1]);
        match m.network_distance(a, b).await {
            Ok(Some(d)) if d >= (2.5 * f.length_m).max(f.length_m + 150.0) => keep.push(f),
            Ok(None) => keep.push(f), // no connection at all: certainly missing
            Ok(Some(_)) => {}
            Err(e) => warn!(error = %e, "connector check failed; dropping fragment"),
        }
    }
    *fragments = keep;
}

async fn match_with_retry(m: &matcher::Matcher, window: &[rp_proto::AbsFix]) -> Result<Vec<matcher::Matched>> {
    let mut delay = Duration::from_millis(250);
    for attempt in 0..4 {
        match m.match_fixes(window).await {
            Ok(r) => return Ok(r),
            Err(e) if attempt < 3 => {
                warn!(error = %e, attempt, "map matching failed, retrying");
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
