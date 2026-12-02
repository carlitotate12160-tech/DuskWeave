//! One authenticated session owns preparation, one START, safe result, then ACK.
mod exchange;
mod watchdog;
use super::qualification::{Manifest, Qualified};
use super::relay::{Pair, https::HttpsPair};
use duskweave::m1_dns::DnsRequest;
use duskweave::m1_effect_control::{HostChannel, HostCommand, HostReply};
use duskweave::m1_https::ipc::{HttpsIpcRequest, HttpsPhase};
use duskweave::m1_inference_permission::LiveBinding;
use duskweave::m1_inference_profile::HTTPS_PUBLIC_RUN_PROFILE;
use duskweave::{Fail, Res};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};
use watchdog::Watchdog;
pub(super) use watchdog::serve as watchdog;
fn binding_of(q: &DnsRequest) -> LiveBinding {
    LiveBinding {
        qualification_ref: q.qualification_ref,
        release_sha256: q.release_sha256.clone(),
        resolver_ipv4: q.resolver_ipv4.clone(),
    }
}
fn open(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    run: uuid::Uuid,
    q: &DnsRequest,
    peer: &UnixStream,
) -> Res<()> {
    if !manifest.matches(&binding_of(q), &q.run_profile) {
        return Err(Fail::Config("live_host_unqualified"));
    }
    let session = super::attempt::open(run, q)?;
    let outcome = exchange(channel, manifest, &session, peer);
    if outcome.is_err() {
        let _ = super::attempt::stop(q.engagement_id, q.campaign_id, q.session_generation);
        let _ = super::attempt::dispose(q.attempt);
    }
    outcome
}

fn exchange(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    session: &super::attempt::Session,
    peer: &UnixStream,
) -> Res<()> {
    let q = &session.request;
    let (mut pair, mut watchdog) = prepare(channel, manifest, session)?;
    let deadline = release(channel, q, &mut pair, &mut watchdog)?;
    let result = exchange::await_result(channel, peer, q, deadline, &mut pair, &mut watchdog)?;
    channel.send_reply(&HostReply::Result { result })?;
    exchange::wait_ack(channel, q, &mut pair, &mut watchdog)
}
fn prepare(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    session: &super::attempt::Session,
) -> Res<(Pair, Watchdog)> {
    let q = &session.request;
    let mut watchdog = Watchdog::start(q)?;
    let pair = Pair::prepare(&manifest.image_digest, session)?;
    watchdog.current()?;
    super::attempt::ready(q.attempt, q.session_generation)?;
    channel.send_reply(&HostReply::Ready {
        attempt: q.attempt,
        generation: q.session_generation,
    })?;
    Ok((pair, watchdog))
}
fn release(
    channel: &mut HostChannel<UnixStream>,
    q: &DnsRequest,
    pair: &mut Pair,
    watchdog: &mut Watchdog,
) -> Res<i64> {
    let ready = Instant::now();
    let deadline = exchange::receive_start(channel, q)?;
    if ready.elapsed() >= Duration::from_millis(1000) {
        return Err(Fail::State("live_effect_start_refused"));
    }
    watchdog.current()?;
    super::attempt::start(q.attempt, q.session_generation, deadline, || {
        pair.start(deadline)
    })?;
    Ok(deadline)
}
fn stop_reply(command: &HostCommand) -> Option<HostReply> {
    match command {
        HostCommand::Stop {
            engagement_id,
            campaign_id,
            generation,
        } => Some(HostReply::Stopped {
            disposal_confirmed: super::attempt::stop(*engagement_id, *campaign_id, *generation),
        }),
        HostCommand::StopRun { run_id } => {
            let (stop_latched, disposal_confirmed) = super::attempt::stop_run(*run_id);
            Some(HostReply::RunStopped {
                run_id: *run_id,
                stop_latched,
                disposal_confirmed,
            })
        }
        HostCommand::StopCampaign {
            engagement_id,
            campaign_id,
        } => {
            let (stop_latched, disposal_confirmed) =
                super::attempt::stop_campaign(*engagement_id, *campaign_id);
            Some(HostReply::CampaignStopped {
                engagement_id: *engagement_id,
                campaign_id: *campaign_id,
                stop_latched,
                disposal_confirmed,
            })
        }
        _ => None,
    }
}
fn is_public_dns_open(qualified: &Qualified, command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::Open { request, .. }
            if qualified.manifest.run_profile == HTTPS_PUBLIC_RUN_PROFILE
                || request.run_profile == HTTPS_PUBLIC_RUN_PROFILE
    )
}
fn dispatch_acquisition(
    channel: &mut HostChannel<UnixStream>,
    qualified: &Qualified,
    command: HostCommand,
) -> Res<()> {
    if is_public_dns_open(qualified, &command) {
        return channel.send_reply(&HostReply::Refused);
    }
    match command {
        HostCommand::Qualify { .. } | HostCommand::Open { .. } | HostCommand::OpenHttps { .. } => {
            acquisition(channel, qualified, command)
        }
        _ => channel.send_reply(&HostReply::Refused),
    }
}
pub(super) fn dispatch(socket: UnixStream, qualified: &Qualified) -> Res<()> {
    let mut channel = HostChannel::new(socket);
    let command = channel.command()?;
    if let Some(reply) = stop_reply(&command) {
        return channel.send_reply(&reply);
    }
    dispatch_acquisition(&mut channel, qualified, command)
}
fn qualify_reply(qualified: &Qualified, binding: &LiveBinding, run_profile: &str) -> HostReply {
    let manifest = &qualified.manifest;
    if manifest.matches(binding, run_profile) {
        HostReply::Qualified {
            qualification_ref: manifest.qualification_ref,
            manifest_sha256: qualified.manifest_sha256.clone(),
            boot_id: manifest.boot_id,
        }
    } else {
        HostReply::Refused
    }
}

fn acquisition(
    channel: &mut HostChannel<UnixStream>,
    qualified: &Qualified,
    command: HostCommand,
) -> Res<()> {
    let peer = channel.peer()?;
    super::qualification::acquisition(qualified)?;
    let manifest = &qualified.manifest;
    let reply = match command {
        HostCommand::Qualify {
            binding,
            run_profile,
        } => qualify_reply(qualified, &binding, &run_profile),
        HostCommand::Open { run_id, request } => {
            return open(channel, manifest, run_id, &request, &peer);
        }
        HostCommand::OpenHttps { run_id, request } => {
            return open_https(channel, manifest, run_id, &request, &peer);
        }
        _ => HostReply::Refused,
    };
    channel.send_reply(&reply)
}

fn binding_of_https(q: &HttpsIpcRequest) -> LiveBinding {
    LiveBinding {
        qualification_ref: q.qualification_ref,
        release_sha256: q.release_sha256.clone(),
        resolver_ipv4: q.resolver_ipv4.clone(),
    }
}

fn open_https(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    run: uuid::Uuid,
    q: &HttpsIpcRequest,
    peer: &UnixStream,
) -> Res<()> {
    if run != q.run_id || !manifest.matches(&binding_of_https(q), &q.run_profile) {
        return Err(Fail::Config("live_host_unqualified"));
    }
    let session = super::attempt::https::open(run, q)?;
    let outcome = exchange_https(channel, manifest, &session, peer);
    if outcome.is_err() {
        let _ = super::attempt::stop(q.engagement_id, q.campaign_id, q.session_generation);
        let _ = super::attempt::dispose(q.attempt);
    }
    outcome
}

fn exchange_https(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    session: &super::attempt::https::HttpsSession,
    peer: &UnixStream,
) -> Res<()> {
    let q = &session.request;
    let (mut pair, mut watchdog) = prepare_https(channel, manifest, session)?;
    let deadline = release_https(channel, q, &mut pair, &mut watchdog)?;
    let result =
        exchange::await_https_result(channel, peer, q, deadline, &mut pair, &mut watchdog)?;
    channel.send_reply(&HostReply::ResultHttps { result })?;
    exchange::wait_https_ack(channel, q, &mut pair, &mut watchdog)
}

fn prepare_https(
    channel: &mut HostChannel<UnixStream>,
    manifest: &Manifest,
    session: &super::attempt::https::HttpsSession,
) -> Res<(HttpsPair, Watchdog)> {
    let q = &session.request;
    let mut watchdog = Watchdog::start_ids(q.attempt, q.session_generation)?;
    let pair = HttpsPair::prepare(&manifest.image_digest, session)?;
    watchdog.current()?;
    super::attempt::https::ready_connect(q.attempt, q.session_generation)?;
    channel.send_reply(&HostReply::ReadyPhase {
        attempt: q.attempt,
        generation: q.session_generation,
        phase: HttpsPhase::Connect,
    })?;
    Ok((pair, watchdog))
}

fn release_https(
    channel: &mut HostChannel<UnixStream>,
    q: &HttpsIpcRequest,
    pair: &mut HttpsPair,
    watchdog: &mut Watchdog,
) -> Res<i64> {
    let ready = Instant::now();
    let deadline = exchange::receive_https_start(channel, q, HttpsPhase::Connect)?;
    if ready.elapsed() >= Duration::from_millis(1000) {
        return Err(Fail::State("live_effect_start_refused"));
    }
    watchdog.current()?;
    super::attempt::https::start_connect(q.attempt, q.session_generation, deadline, || {
        pair.start_connect(deadline)
    })?;
    Ok(deadline)
}

#[cfg(test)]
#[path = "../../../tests/m1_live_dns/units/launcher_control.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/m1_live_dns/units/launcher_public_control.rs"]
mod public_tests;
