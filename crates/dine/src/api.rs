//! One handler for every client stream, local or remote. The first frame is
//! the request. `authorize` decides before anything else runs.

use crate::authz::{Principal, authorize};
use crate::client::Stream;
use crate::daemon::Daemon;
use crate::wire::{read_frame_limited, write_frame};
use dine_proto::{Event, Request, Response};
use iroh::PublicKey;
use std::sync::Arc;
use std::time::Duration;

pub async fn serve(
    d: Arc<Daemon>,
    mut p: Principal,
    remote: Option<PublicKey>,
    mut s: impl Stream,
) -> anyhow::Result<()> {
    // Joining machines and preview keys only ever send small requests.
    let max = match p {
        Principal::Joining | Principal::Preview(_) | Principal::Pairing(_) => 4 * 1024,
        Principal::Machine(_) => dine_proto::frame::MAX_FRAME,
        Principal::Owner | Principal::Client(_) | Principal::LanOpen | Principal::User { .. } => {
            dine_proto::frame::MAX_FRAME
        }
    };
    let raw: serde_json::Value = read_frame_limited(&mut s, max, Duration::from_secs(30)).await?;
    let mut req: Request = match serde_json::from_value(raw.clone()) {
        Ok(r) => r,
        // An app or machine newer than this dined: say so, never drop it.
        Err(e) => {
            let op = raw["op"].as_str().unwrap_or("?").to_owned();
            tracing::warn!("refused a request this dine cannot read ({op}): {e}");
            let message = format!(
                "{} runs a dine that does not know the request {op}; update dine there ({e})",
                d.name()
            );
            return write_frame(&mut s, &Response::Error { message }).await;
        }
    };
    // A connection opened before a revoke may still be in flight: check each request.
    if let (Principal::Client(_), Some(k)) = (&p, &remote)
        && !d.is_client(k)
    {
        let message = "this device was removed from the fleet".to_owned();
        return write_frame(&mut s, &Response::Error { message }).await;
    }
    // Another machine's LAN gateway vouches for a signed-in person: only a
    // device of the fleet may, and the request then runs with that person's role.
    // The role is this machine's list's, not the gateway's word.
    // The device that vouched, kept: a device it lets in leaves with it.
    let mut vouched_by = None;
    if let Request::AsUser {
        email,
        request,
        profile_head,
        ..
    } = req
    {
        if let Principal::Client(k) = &p {
            vouched_by = Some(*k);
        }
        // Only a device the control plane marked as a sign-in gateway speaks
        // for a person: a plain device acts as the owner's, never as
        // anyone else.
        let gateway = matches!(&p, Principal::Client(k) if d.is_gateway(k));
        if !gateway || matches!(*request, Request::AsUser { .. }) {
            let message = "not allowed: only a sign-in gateway speaks for a person".to_owned();
            return write_frame(&mut s, &Response::Error { message }).await;
        }
        p = match d.listed_person_now(&email, profile_head).await {
            Ok(p) => p,
            Err(message) => return write_frame(&mut s, &Response::Error { message }).await,
        };
        req = *request;
    }
    // A sign-in gateway's own requests (nobody named) have the rights of
    // the app on a LAN-open port, never a device's: it lets no device in
    // and moves nothing only a device may. It still passes previews of
    // this machine's sandboxes on, each with its own cookie.
    if let Principal::Client(k) = &p
        && d.is_gateway(k)
        && !matches!(req, Request::PreviewHttp)
    {
        p = Principal::LanOpen;
    }
    if !authorize(&p, &req, crate::daemon::now()) {
        let message = "not allowed".to_owned();
        return write_frame(&mut s, &Response::Error { message }).await;
    }
    if let Err(message) = d.member_scope(&p, &req) {
        return write_frame(&mut s, &Response::Error { message }).await;
    }
    // A worker passes requests on as itself: what it signs for, and where
    // "here" is, is the machine on the other end, never one it names.
    if let Request::ToControlPlane { machine, .. } = &req
        && remote.map(|k| k.to_string()).as_ref() != Some(machine)
    {
        let message = "a worker passes requests on as itself only".to_owned();
        return write_frame(&mut s, &Response::Error { message }).await;
    }
    // Once the role the fleet log gives this machine moved, nothing is
    // answered from the old one until dined restarts in the new one.
    if let Err(e) = d.refuse_while_role_moves(&req) {
        let message = format!("{e:#}");
        return write_frame(&mut s, &Response::Error { message }).await;
    }
    // A paused sandbox starts again for whatever needs it, and is not
    // paused while the request, terminal or tunnel lasts (docs/pause.md).
    let _held = match crate::pause::wakes(&req) {
        Some(ws) => {
            let agent = match &req {
                Request::Attach { agent } => Some(agent.index),
                _ => None,
            };
            match d.hold(ws, agent).await {
                Ok(h) => Some(h),
                Err(e) => {
                    let message = format!("{e:#}");
                    return write_frame(&mut s, &Response::Error { message }).await;
                }
            }
        }
        None => None,
    };
    let resp = match req {
        // A stream ends once its person may no longer have it open.
        Request::Attach { agent } => {
            let ws = agent.workspace.clone();
            return until_revoked(&d, &p, Some(&ws), d.attach(s, agent)).await;
        }
        Request::Watch { usage } => {
            let w = watch(d.clone(), p.clone(), usage, s);
            return until_revoked(&d, &p, None, w).await;
        }
        Request::Tunnel { workspace, port } => {
            let ws = workspace.clone();
            return until_revoked(&d, &p, Some(&ws), d.tunnel(s, workspace, port)).await;
        }
        Request::VoiceStream { dictate } => {
            return until_revoked(&d, &p, None, d.voice_stream(s, dictate)).await;
        }
        Request::PreviewHttp => return until_revoked(&d, &p, None, d.preview_http(s)).await,
        Request::WorkPackStream {
            workspace,
            project,
            haves,
            no_session,
        } => {
            let who = p.describe();
            let f = d.work_pack_stream(s, &who, &workspace, project.as_deref(), haves, !no_session);
            return until_revoked(&d, &p, Some(&workspace), f).await;
        }
        // Steps of the answer as they happen, then the answer.
        Request::Propose {
            text,
            catalog,
            stream: true,
        } => {
            // Its asker's signature goes on with it to the control plane.
            let proof = crate::grants::proof_of(&raw);
            return crate::daemon::grants::PROOF
                .scope(proof, d.propose_stream(s, text, catalog, &p))
                .await;
        }
        // A worker relaying an app's streamed ask: streamed back, with the
        // rights of whoever asked the worker.
        Request::ToControlPlane {
            from,
            request,
            machine,
            proof,
        } if matches!(*request, Request::Propose { stream: true, .. }) => {
            let asker = match d.worker_asker(from, &machine, &request, proof.as_ref()) {
                Ok(p) => p,
                Err(e) => {
                    let message = format!("{e:#}");
                    return write_frame(&mut s, &Response::Error { message }).await;
                }
            };
            let Request::Propose { text, catalog, .. } = *request else {
                unreachable!("matched above");
            };
            return d.propose_stream(s, text, catalog, &asker).await;
        }
        Request::FileUploadStream { sha256, size } => {
            return d.file_upload_stream(s, &sha256, size).await;
        }
        Request::JoinFleet { code, name, relay } => {
            let remote = remote.ok_or_else(|| anyhow::anyhow!("joining needs a remote key"))?;
            d.join_fleet(remote, &code, &name, &relay)
        }
        Request::SyncFleet {
            fleet,
            profile_head,
            schedules,
            updates,
        } => d.sync_fleet(&fleet, profile_head, schedules, updates, remote),
        // Here, not in `handle`, which it calls: one level of it per stream.
        Request::ToControlPlane {
            from,
            machine,
            request,
            proof,
        } => d.from_worker(from, machine, *request, proof).await,
        // A device's signature on a request that grants travels with it,
        // for the control plane to check (`crate::grants`).
        other => {
            let proof = crate::grants::proof_of(&raw);
            match proof.as_ref().map(|p| d.check_signed(p)) {
                Some(Err(message)) => {
                    return write_frame(&mut s, &Response::Error { message }).await;
                }
                // The CLI at this machine, signed in as a device: its use.
                Some(Ok(Some(Principal::Client(k)))) if p == Principal::Owner => {
                    d.device_used(k, dine_proto::Via::Local)
                }
                _ => {}
            }
            crate::daemon::VOUCHED_BY
                .scope(
                    vouched_by,
                    crate::daemon::grants::PROOF.scope(proof, d.handle(other, &p)),
                )
                .await
        }
    };
    let resp = resp.unwrap_or_else(|e| Response::Error {
        message: format!("{e:#}"),
    });
    write_frame(&mut s, &resp).await
}

/// Runs the stream `f` until it ends or `p` may no longer keep it open
/// (`Daemon::revoked`), about sandbox `workspace` if it names one.
async fn until_revoked(
    d: &Daemon,
    p: &Principal,
    workspace: Option<&dine_proto::WorkspaceId>,
    f: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    // The revocation first: with it and the stream's next event both
    // ready, an unbiased select could still send the event.
    tokio::select! {
        biased;
        () = d.revoked(p, workspace) => Ok(()),
        r = f => r,
    }
}

/// Sends the workspace list now and again after every change. With
/// `usage`, also every resource-use sample dined takes, showing only the
/// sandboxes this watcher may see.
async fn watch(
    d: Arc<Daemon>,
    p: Principal,
    usage: bool,
    mut s: impl Stream,
) -> anyhow::Result<()> {
    let mut changes = d.subscribe();
    let mut samples = usage.then(|| d.usage_subscribe());
    write_frame(&mut s, &Response::Ok).await?;
    changes.mark_changed();
    // The first list names the build (and the OS), so the app hears it on every connect and reconnect.
    let mut build = Some(dine_proto::ServedBuild {
        build: crate::update::this_build(),
        web: crate::app::web_bundle().to_owned(),
        api: dine_proto::API_LEVEL,
    });
    let mut previews = Some(d.preview_path());
    let mut os = Some(crate::machine::this_os());
    loop {
        let sample = async {
            match samples.as_mut() {
                Some(rx) => rx.changed().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            r = changes.changed() => {
                r?;
                // Coalesce bursts, such as a status flip during creation.
                tokio::time::sleep(Duration::from_millis(50)).await;
                changes.borrow_and_update();
                let workspaces = d.infos_for(&p);
                let first = (build.take(), previews.take(), os.take());
                write_frame(&mut s, &Event::Workspaces { workspaces, build: first.0, previews: first.1, os: first.2 }).await?;
            }
            r = sample => {
                r?;
                let Some(u) = samples.as_mut().and_then(|rx| rx.borrow_and_update().clone()) else {
                    continue;
                };
                let usage = d.usage_for(&p, (*u).clone());
                write_frame(&mut s, &Event::Usage { usage }).await?;
            }
        }
    }
}
