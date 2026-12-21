// Drives `dine daemon --lan-open` with Node's global WebSocket.
// Usage: node e2e-lan-open.mjs <ws-url> <origin> <phase> [machine-name]
//   local:   List, Watch and Fleet on this machine, refusals, the Origin rule.
//   fleet:   the same WebSocket reaching machine <machine-name> through the
//            LAN gateway: Fleet, List, Watch, a new agent, attach, refusals.
//   revoked: after `dine revoke <gateway>`, forwarding stops with a clear error.
const [url, origin, phase, remoteName] = process.argv.slice(2);

function frame(obj) {
	const body = Buffer.from(JSON.stringify(obj));
	const out = Buffer.alloc(4 + body.length);
	out.writeUInt32BE(body.length, 0);
	body.copy(out, 4);
	return out;
}

function termFrame(kind, payload) {
	const out = Buffer.alloc(5 + payload.length);
	out[0] = kind;
	out.writeUInt32BE(payload.length, 1);
	payload.copy(out, 5);
	return out;
}

/** One request stream: send `req`, collect frames, then raw bytes once `raw` is set. */
function open(req, { from = origin, machine } = {}) {
	const target = machine ? `${url}?machine=${encodeURIComponent(machine)}` : url;
	// The sign-in proxy's secret, which dined requires of every connection.
	const headers = { "X-Dine-Proxy-Secret": process.env.DINE_LAN_PROXY_SECRET ?? "" };
	if (from) headers.Origin = from;
	const ws = new WebSocket(target, { headers });
	ws.binaryType = "arraybuffer";
	let buf = Buffer.alloc(0);
	let wake = () => {};
	let failed = null;
	let closed = false;
	ws.onopen = () => ws.send(frame(req));
	ws.onerror = (e) => {
		failed = new Error(`refused: ${e.message ?? e.type}`);
		wake();
	};
	ws.onclose = () => {
		closed = true;
		wake();
	};
	ws.onmessage = (m) => {
		buf = Buffer.concat([buf, Buffer.from(m.data)]);
		wake();
	};
	const until = async (ready, what, ms = 10000) => {
		const deadline = Date.now() + ms;
		for (;;) {
			const r = ready();
			if (r !== undefined) return r;
			if (failed) throw failed;
			if (closed) throw new Error(`closed while waiting for ${what}`);
			const left = deadline - Date.now();
			if (left <= 0) throw new Error(`timed out waiting for ${what} on ${JSON.stringify(req)}`);
			await new Promise((r) => {
				wake = r;
				setTimeout(r, left);
			});
		}
	};
	return {
		ws,
		async frame(ms) {
			return until(
				() => {
					if (buf.length < 4 || buf.length < 4 + buf.readUInt32BE(0)) return undefined;
					const len = buf.readUInt32BE(0);
					const f = JSON.parse(buf.subarray(4, 4 + len).toString());
					buf = buf.subarray(4 + len);
					return f;
				},
				"a frame",
				ms,
			);
		},
		async text(needle, ms) {
			let seen = "";
			return until(
				() => {
					// Terminal frames: [type][len u32][payload]; data is type 1.
					while (buf.length >= 5 && buf.length >= 5 + buf.readUInt32BE(1)) {
						const len = buf.readUInt32BE(1);
						if (buf[0] === 1) seen += buf.subarray(5, 5 + len).toString();
						buf = buf.subarray(5 + len);
					}
					return seen.includes(needle) ? seen : undefined;
				},
				JSON.stringify(needle),
				ms,
			);
		},
		send: (b) => ws.send(b),
		close: () => ws.close(),
	};
}

async function request(req, opts) {
	const s = open(req, opts);
	try {
		return await s.frame(opts?.ms);
	} finally {
		s.close();
	}
}

function check(ok, what) {
	if (!ok) {
		console.error(`FAIL: ${what}`);
		process.exit(1);
	}
	console.log(`ok: ${what}`);
}

const fleet = await request({ op: "fleet" });
const self = fleet.machines[0];

if (phase === "local") {
	const list = await request({ op: "list" });
	check(list.result === "workspaces" && Array.isArray(list.workspaces), `List returns workspaces: ${JSON.stringify(list)}`);

	const w = open({ op: "watch" });
	const [ack, event] = [await w.frame(), await w.frame()];
	w.close();
	check(ack.result === "ok" && event.event === "workspaces", `Watch streams workspaces: ${JSON.stringify(event)}`);

	check(fleet.result === "fleet" && self?.name === "lan-open-box", "Fleet lists the answering machine first");
	const gw = fleet.clients.find((c) => c.name === "lan-open-box LAN gateway");
	check(!!gw, `the LAN gateway is a client of the fleet: ${JSON.stringify(fleet.clients)}`);

	const add = await request({ op: "add_client", key: self.id, name: "laptop" });
	check(add.result === "error" && add.message === "not allowed", "adding a device is refused");

	const revoke = await request({ op: "revoke", id: self.id });
	check(revoke.result === "error" && revoke.message.includes("only the owner"), "removing a machine is refused");

	const stranger = await request({ op: "list" }, { machine: gw.id });
	check(stranger.result === "error" && stranger.message.includes("not a machine of this fleet"), `a key that is not a machine is refused: ${stranger.message}`);
	const garbage = await request({ op: "list" }, { machine: "nope" });
	check(garbage.result === "error" && garbage.message.includes("not a machine id"), `a bad machine id is refused: ${garbage.message}`);

	for (const bad of ["https://evil.example.com", undefined]) {
		const refused = await request({ op: "list" }, { from: bad ?? "" }).then(
			() => false,
			() => true,
		);
		check(refused, `Origin ${bad ?? "(none)"} is refused`);
	}
	const elsewhere = await request({ op: "list" }, { from: "https://evil.example.com", machine: self.id }).then(
		() => false,
		() => true,
	);
	check(elsewhere, "a foreign Origin is refused whichever machine it names");
}

if (phase === "fleet") {
	check(fleet.machines.length === 2 && self.name === "lan-open-box", `Fleet lists both machines, this one first: ${fleet.machines.map((m) => m.name)}`);
	const b = fleet.machines.find((m) => m.name === remoteName);
	check(!!b, `machine ${remoteName} is in the fleet`);
	const on = { machine: b.id };

	const started = Date.now();
	let list;
	for (;;) {
		list = await request({ op: "list" }, { ...on, ms: 30000 });
		if (list.result === "workspaces" || Date.now() - started > 60000) break;
		console.log(`  waiting for ${remoteName}: ${list.message}`);
		await new Promise((r) => setTimeout(r, 500));
	}
	check(list.result === "workspaces", `List on ${remoteName} through this machine, first answer after ${Date.now() - started} ms: ${JSON.stringify(list).slice(0, 200)}`);

	const w = open({ op: "watch" }, on);
	const [ack, event] = [await w.frame(30000), await w.frame(30000)];
	check(ack.result === "ok" && event.event === "workspaces", `Watch on ${remoteName} streams its workspaces`);

	const created = await request({ op: "new", projects: [], agent: { harness: { kind: "command", line: "sh -c 'echo through-the-gateway; cat'" }, prompt: null }, credentials: null }, { ...on, ms: 60000 });
	check(created.result === "created", `a new agent on ${remoteName}: ${JSON.stringify(created)}`);
	const agent = created.agent;

	// The watch on B sees it, running and past starting.
	let running = false;
	const deadline = Date.now() + 240000;
	while (!running && Date.now() < deadline) {
		const e = await w.frame(deadline - Date.now());
		const a = e.workspaces?.flatMap((x) => x.agents.map((g) => ({ ...g, ws: x }))).find((g) => g.id === agent);
		if (a?.ws.state === "failed") check(false, `the sandbox failed: ${a.ws.detail}`);
		running = a?.ws.state === "running" && a.status.state !== "starting";
	}
	w.close();
	check(running, `Watch on ${remoteName} shows the agent running`);
	console.log(`AGENT ${agent}`);

	const t = open({ op: "attach", agent }, on);
	const ok = await t.frame(30000);
	check(ok.result === "ok", `attach on ${remoteName}: ${JSON.stringify(ok)}`);
	t.send(termFrame(0, Buffer.from(JSON.stringify({ interactive: true, cols: 100, rows: 30 }))));
	await t.text("through-the-gateway", 30000);
	t.send(termFrame(1, Buffer.from("echoed-over-the-lan\r")));
	await t.text("echoed-over-the-lan", 30000);
	t.close();
	check(true, "attach echoes typed input through the gateway");

	const ws = agent.split(".")[0];
	const add = await request({ op: "add_client", key: self.id, name: "laptop" }, on);
	check(add.result === "error" && add.message === "not allowed", `adding a device on ${remoteName} is refused`);
	const mount = await request({ op: "update_policy", workspace: ws, change: { change: "mount", host: "/", guest: "/host", read_only: false } }, on);
	check(mount.result === "error" && mount.message === "not allowed", `a mount on ${remoteName} is refused`);
	const invite = await request({ op: "create_invite" }, on);
	check(invite.result === "error" && invite.message === "not allowed", `an invite on ${remoteName} is refused`);
	for (const m of fleet.machines) {
		const r = await request({ op: "revoke", id: m.id }, on);
		check(r.result === "error" && r.message.includes("only the owner"), `removing ${m.name} through ${remoteName} is refused`);
	}
}

if (phase === "revoked") {
	const b = fleet.machines.find((m) => m.name === remoteName);
	const r = await request({ op: "list" }, { machine: b.id, ms: 30000 });
	check(r.result === "error" && r.message.includes("LAN gateway was removed"), `forwarding stops after the gateway is revoked: ${r.message}`);
	const here = await request({ op: "list" });
	check(here.result === "workspaces", "this machine still answers");
}
process.exit(0);
