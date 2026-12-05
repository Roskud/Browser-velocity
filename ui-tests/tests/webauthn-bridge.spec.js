// WebAuthn for an engine with none of its own (src/security/webauthn.js),
// over a stand-in of the engine's bridge: what the page's call becomes for
// the browser, and what the browser's answer becomes for the page.
const { test, expect } = require("@playwright/test");
const fs = require("fs");
const path = require("path");

const script = fs.readFileSync(path.join(__dirname, "..", "..", "src", "security", "webauthn.js"), "utf8");

/** A page with the script over a bridge that keeps what it is asked in
 * `window.asked` and answers with `window.answers[kind]` (a value, or
 * {reject: {name, message}}), or waits when there is none. */
async function open(page) {
  await page.addInitScript(() => {
    window.asked = [];
    window.answers = {};
    window.__velocityWebAuthnTransport = {
      request(kind, payload) {
        window.asked.push({ kind, payload: JSON.parse(JSON.stringify(payload)) });
        const answer = window.answers[kind];
        if (answer === undefined) return new Promise(() => {});
        return answer && answer.reject ? Promise.reject(answer.reject) : Promise.resolve(answer);
      },
    };
  });
  await page.addInitScript(script);
  await page.route("https://login.test/", (route) => route.fulfill({ contentType: "text/html", body: "<p>login</p>" }));
  await page.goto("https://login.test/");
}

const b64 = (bytes) => Buffer.from(bytes).toString("base64url");

test("create sends base64url and builds the credential the page expects", async ({ page }) => {
  await open(page);
  const answer = {
    id: b64([9, 9, 9]),
    rawId: b64([9, 9, 9]),
    type: "public-key",
    authenticatorAttachment: "cross-platform",
    response: {
      clientDataJSON: b64(Buffer.from('{"type":"webauthn.create"}')),
      attestationObject: b64([0xa0]),
      authenticatorData: b64([1, 2, 3]),
      transports: ["usb"],
      publicKey: b64([0x30, 0x59]),
      publicKeyAlgorithm: -7,
    },
    clientExtensionResults: {},
  };
  const seen = await page.evaluate(async (answer) => {
    window.answers.create = answer;
    const credential = await navigator.credentials.create({
      publicKey: {
        rp: { name: "Login", id: "login.test" },
        user: { id: new Uint8Array([1, 2]), name: "me", displayName: "Me" },
        challenge: new Uint8Array(32).fill(7).buffer,
        pubKeyCredParams: [{ type: "public-key", alg: -7 }],
        excludeCredentials: [{ type: "public-key", id: new Uint8Array([5]) }],
      },
    });
    const view = (buffer) => Array.from(new Uint8Array(buffer));
    let constructed = null;
    try {
      new PublicKeyCredential();
    } catch (error) {
      constructed = error.message;
    }
    return {
      asked: window.asked,
      isCredential: credential instanceof PublicKeyCredential,
      isAttestation: credential.response instanceof AuthenticatorAttestationResponse,
      id: credential.id,
      rawId: view(credential.rawId),
      type: credential.type,
      attachment: credential.authenticatorAttachment,
      clientData: new TextDecoder().decode(credential.response.clientDataJSON),
      transports: credential.response.getTransports(),
      publicKey: view(credential.response.getPublicKey()),
      algorithm: credential.response.getPublicKeyAlgorithm(),
      json: credential.toJSON().response.attestationObject,
      extensions: credential.getClientExtensionResults(),
      constructed,
    };
  }, answer);
  expect(seen.asked).toEqual([
    {
      kind: "create",
      payload: {
        id: 1,
        publicKey: {
          rp: { id: "login.test", name: "Login" },
          user: { id: "AQI", name: "me", displayName: "Me" },
          challenge: b64(Array(32).fill(7)),
          pubKeyCredParams: [{ type: "public-key", alg: -7 }],
          excludeCredentials: [{ type: "public-key", id: "BQ" }],
        },
      },
    },
  ]);
  expect(seen.isCredential && seen.isAttestation).toBe(true);
  expect(seen.id).toBe(answer.id);
  expect(seen.rawId).toEqual([9, 9, 9]);
  expect(seen.type).toBe("public-key");
  expect(seen.attachment).toBe("cross-platform");
  expect(seen.clientData).toBe('{"type":"webauthn.create"}');
  expect(seen.transports).toEqual(["usb"]);
  expect(seen.publicKey).toEqual([0x30, 0x59]);
  expect(seen.algorithm).toBe(-7);
  expect(seen.json).toBe(answer.response.attestationObject);
  expect(seen.extensions).toEqual({});
  expect(seen.constructed).toBe("Illegal constructor");
});

test("get builds an assertion, and refusals reject as DOM exceptions", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async (b) => {
    window.answers.get = {
      id: b.id,
      rawId: b.id,
      type: "public-key",
      response: { clientDataJSON: b.data, authenticatorData: b.data, signature: b.sig, userHandle: null },
    };
    const credential = await navigator.credentials.get({
      publicKey: { challenge: new Uint8Array(16), rpId: "login.test", allowCredentials: [{ type: "public-key", id: new Uint8Array([4, 2]) }] },
    });
    const out = {
      isAssertion: credential.response instanceof AuthenticatorAssertionResponse,
      signature: Array.from(new Uint8Array(credential.response.signature)),
      userHandle: credential.response.userHandle,
      payload: window.asked[0].payload.publicKey,
    };
    window.answers.get = { reject: { name: "SecurityError", message: "not this site's" } };
    try {
      await navigator.credentials.get({ publicKey: { challenge: new Uint8Array(16), rpId: "other.test" } });
    } catch (error) {
      out.refused = [error instanceof DOMException, error.name, error.message];
    }
    window.answers.get = { reject: { name: "TypeError", message: "challenge is missing" } };
    try {
      await navigator.credentials.get({ publicKey: { challenge: new Uint8Array(16) } });
    } catch (error) {
      out.typeError = error instanceof TypeError;
    }
    try {
      await navigator.credentials.get({ mediation: "conditional", publicKey: { challenge: new Uint8Array(16) } });
    } catch (error) {
      out.conditional = error.name;
    }
    try {
      await navigator.credentials.create({ publicKey: { challenge: "not bytes", user: { id: new Uint8Array(1) } } });
    } catch (error) {
      out.badBytes = error instanceof TypeError;
    }
    out.conditionalAvailable = await PublicKeyCredential.isConditionalMediationAvailable();
    return out;
  }, { id: b64([4, 2]), data: b64([1]), sig: b64([3, 3]) });
  expect(seen.isAssertion).toBe(true);
  expect(seen.signature).toEqual([3, 3]);
  expect(seen.userHandle).toBe(null);
  expect(seen.payload).toEqual({
    challenge: b64(Array(16).fill(0)),
    rpId: "login.test",
    allowCredentials: [{ type: "public-key", id: "BAI" }],
  });
  expect(seen.refused).toEqual([true, "SecurityError", "not this site's"]);
  expect(seen.typeError).toBe(true);
  expect(seen.conditional).toBe("NotSupportedError");
  expect(seen.badBytes).toBe(true);
  expect(seen.conditionalAvailable).toBe(false);
});

test("an aborted ceremony rejects and tells the browser to stop", async ({ page }) => {
  await open(page);
  const seen = await page.evaluate(async () => {
    const controller = new AbortController();
    const pending = navigator.credentials.get({ signal: controller.signal, publicKey: { challenge: new Uint8Array(16) } });
    controller.abort();
    let name = null;
    try {
      await pending;
    } catch (error) {
      name = error.name;
    }
    let early = null;
    try {
      await navigator.credentials.get({ signal: AbortSignal.abort(), publicKey: { challenge: new Uint8Array(16) } });
    } catch (error) {
      early = error.name;
    }
    return { name, early, asked: window.asked.map((a) => [a.kind, a.payload.id]) };
  });
  expect(seen.name).toBe("AbortError");
  expect(seen.early).toBe("AbortError");
  expect(seen.asked).toEqual([
    ["get", 1],
    ["cancel", 1],
  ]);
});
