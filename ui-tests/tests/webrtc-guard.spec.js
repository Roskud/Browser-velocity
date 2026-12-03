// The guard every document of a context gets where WebRTC must not send UDP
// around the proxy (src/webview/webrtc_guard.js): WebView2 does not honour
// the engine's own switch for that policy. Run here in Chromium, the engine
// of WebView2, against a stand-in STUN server on this computer's own
// address: without the guard a call reaches it, with the guard nothing does.
const { test, expect } = require("@playwright/test");
const dgram = require("dgram");
const fs = require("fs");
const os = require("os");
const path = require("path");

const guard = fs.readFileSync(path.join(__dirname, "..", "..", "src", "webview", "webrtc_guard.js"), "utf8");

/** This computer's address outside itself, where WebRTC's sockets are. */
function ownAddress() {
  for (const addresses of Object.values(os.networkInterfaces())) {
    for (const address of addresses || []) {
      if (address.family === "IPv4" && !address.internal) return address.address;
    }
  }
  return null;
}

/** A UDP socket that only counts what reaches it. */
async function standIn() {
  const host = ownAddress();
  test.skip(!host, "this computer has no address outside itself");
  const socket = dgram.createSocket("udp4");
  const packets = [];
  socket.on("message", (message) => packets.push(message.length));
  await new Promise((resolve) => socket.bind(0, host, resolve));
  return { socket, packets, stun: `${host}:${socket.address().port}` };
}

/** A page of its own, loaded by a navigation: init scripts run only in a
 * new document, so setContent (which writes into the old one) would not do. */
async function open(page) {
  await page.route("http://guard.test/", (route) => route.fulfill({ contentType: "text/html", body: "<p>call</p>" }));
  await page.goto("http://guard.test/");
}

/** A call made in the page: its candidates, and the configuration it got. */
function call(page, iceServers) {
  return page.evaluate(async (iceServers) => {
    const peer = new RTCPeerConnection({ iceServers });
    const candidates = [];
    peer.onicecandidate = (event) => {
      if (event.candidate && event.candidate.candidate) candidates.push(event.candidate.candidate);
    };
    peer.createDataChannel("probe");
    const gathered = new Promise((resolve) => {
      peer.onicegatheringstatechange = () => peer.iceGatheringState === "complete" && resolve();
      setTimeout(resolve, 6000);
    });
    await peer.setLocalDescription(await peer.createOffer());
    await gathered;
    const configuration = peer.getConfiguration();
    peer.close();
    return {
      candidates,
      policy: configuration.iceTransportPolicy,
      servers: configuration.iceServers.map((server) => [].concat(server.urls)),
    };
  }, iceServers);
}

test("without the guard a call reaches the STUN server (the check proves something)", async ({ page }) => {
  const server = await standIn();
  try {
    await open(page);
    const result = await call(page, [{ urls: `stun:${server.stun}` }]);
    await expect.poll(() => server.packets.length).toBeGreaterThan(0);
    expect(result.candidates.length).toBeGreaterThan(0);
  } finally {
    server.socket.close();
  }
});

test("with the guard a call sends nothing and gathers no candidate", async ({ page }) => {
  const server = await standIn();
  try {
    await page.addInitScript(guard);
    await open(page);
    const result = await call(page, [
      { urls: `stun:${server.stun}` },
      { urls: [`turn:${server.stun}`, `turn:${server.stun}?transport=udp`], username: "u", credential: "p" },
    ]);
    // Long enough for a STUN request and its first retries to arrive.
    await page.waitForTimeout(1500);
    expect(server.packets).toEqual([]);
    expect(result.candidates).toEqual([]);
    expect(result.policy).toBe("relay");
    expect(result.servers).toEqual([]);
  } finally {
    server.socket.close();
  }
});

test("the guard keeps TURN over TCP and TLS, and holds for a configuration set later", async ({ page }) => {
  await page.addInitScript(guard);
  await open(page);
  const result = await page.evaluate(() => {
    const peer = new RTCPeerConnection({
      iceServers: [
        { urls: ["stun:stun.example:3478", "turn:turn.example:3478?transport=tcp"], username: "u", credential: "p" },
        { urls: "turns:turn.example:443", username: "u", credential: "p" },
        { urls: "turn:turn.example:3478", username: "u", credential: "p" },
      ],
      iceTransportPolicy: "all",
    });
    const first = peer.getConfiguration();
    peer.setConfiguration({ iceServers: [{ urls: "stun:stun.example:3478" }], iceTransportPolicy: "all" });
    const later = peer.getConfiguration();
    peer.close();
    return {
      first: { policy: first.iceTransportPolicy, servers: first.iceServers.map((server) => [].concat(server.urls)) },
      later: { policy: later.iceTransportPolicy, servers: later.iceServers.map((server) => [].concat(server.urls)) },
      // Pages that check what they got still see a real RTCPeerConnection.
      same: peer instanceof RTCPeerConnection && typeof RTCPeerConnection.generateCertificate === "function",
    };
  });
  expect(result.first).toEqual({
    policy: "relay",
    servers: [["turn:turn.example:3478?transport=tcp"], ["turns:turn.example:443"]],
  });
  expect(result.later).toEqual({ policy: "relay", servers: [] });
  expect(result.same).toBe(true);
});

test("the guard is put in place once, and a page still has to use new", async ({ page }) => {
  await page.addInitScript(guard);
  await page.addInitScript(guard);
  await open(page);
  const result = await page.evaluate(() => {
    let error = "";
    try {
      RTCPeerConnection();
    } catch (problem) {
      error = problem.constructor.name;
    }
    const peer = new RTCPeerConnection({ iceServers: [{ urls: "stun:stun.example:3478" }] });
    const policy = peer.getConfiguration().iceTransportPolicy;
    peer.close();
    return { error, policy, marked: RTCPeerConnection.__velocityKeptToProxy === true };
  });
  expect(result).toEqual({ error: "TypeError", policy: "relay", marked: true });
});
