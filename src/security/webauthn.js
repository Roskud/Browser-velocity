// Velocity Browser - WebAuthn (passkeys, security keys) for an engine that
// has none of its own (Servo answers navigator.credentials with
// NotSupported). Put into top documents before the page's own scripts,
// over the bridge of the engine's layer:
//   transport.request(kind, payload) -> Promise of the browser's answer,
//   or a rejection {name, message} (a DOMException's name).
// kind: "create" / "get" ({id, publicKey}), "cancel" ({id}), "available".
//
// What is checked and signed - the relying party, the client data - is the
// browser's (src/security/webauthn.rs), from the origin the bridge recorded,
// never from what this script or the page says. This only turns the page's
// BufferSources into base64url and the answers into the objects pages use.
(function install(global, transport) {
  "use strict";
  if (!transport || global.__velocityWebAuthn) return;

  function bytesOf(source) {
    if (source instanceof ArrayBuffer) return new Uint8Array(source);
    if (ArrayBuffer.isView(source)) return new Uint8Array(source.buffer, source.byteOffset, source.byteLength);
    throw new TypeError("Expected a BufferSource");
  }

  function toBase64url(source) {
    let text = "";
    for (const byte of bytesOf(source)) text += String.fromCharCode(byte);
    return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  }

  function fromBase64url(text) {
    const plain = String(text).replace(/-/g, "+").replace(/_/g, "/");
    const binary = atob(plain + "===".slice((plain.length + 3) % 4));
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
    return out.buffer;
  }

  function credentialList(list) {
    if (!list) return undefined;
    return Array.from(list, (entry) => ({
      type: entry.type,
      id: toBase64url(entry.id),
      transports: entry.transports ? Array.from(entry.transports) : undefined,
    }));
  }

  function encodeCreate(options) {
    return {
      rp: { id: options.rp && options.rp.id, name: options.rp && options.rp.name },
      user: {
        id: toBase64url(options.user.id),
        name: options.user.name,
        displayName: options.user.displayName,
      },
      challenge: toBase64url(options.challenge),
      pubKeyCredParams: Array.from(options.pubKeyCredParams || [], (p) => ({ type: p.type, alg: p.alg })),
      timeout: options.timeout,
      excludeCredentials: credentialList(options.excludeCredentials),
      authenticatorSelection: options.authenticatorSelection,
      attestation: options.attestation,
    };
  }

  function encodeGet(options) {
    return {
      challenge: toBase64url(options.challenge),
      rpId: options.rpId,
      allowCredentials: credentialList(options.allowCredentials),
      userVerification: options.userVerification,
      timeout: options.timeout,
    };
  }

  const hidden = new WeakMap();

  // As in browsers, pages cannot make these themselves.
  class AuthenticatorResponse {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
    get clientDataJSON() {
      return hidden.get(this).clientDataJSON;
    }
  }

  class AuthenticatorAttestationResponse extends AuthenticatorResponse {
    get attestationObject() {
      return hidden.get(this).attestationObject;
    }
    getTransports() {
      return hidden.get(this).transports.slice();
    }
    getAuthenticatorData() {
      return hidden.get(this).authenticatorData;
    }
    getPublicKey() {
      return hidden.get(this).publicKey;
    }
    getPublicKeyAlgorithm() {
      return hidden.get(this).publicKeyAlgorithm;
    }
  }

  class AuthenticatorAssertionResponse extends AuthenticatorResponse {
    get authenticatorData() {
      return hidden.get(this).authenticatorData;
    }
    get signature() {
      return hidden.get(this).signature;
    }
    get userHandle() {
      return hidden.get(this).userHandle;
    }
  }

  class PublicKeyCredential {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
    get id() {
      return hidden.get(this).id;
    }
    get rawId() {
      return hidden.get(this).rawId;
    }
    get type() {
      return "public-key";
    }
    get response() {
      return hidden.get(this).response;
    }
    get authenticatorAttachment() {
      return hidden.get(this).authenticatorAttachment;
    }
    getClientExtensionResults() {
      return {};
    }
    toJSON() {
      return JSON.parse(JSON.stringify(hidden.get(this).json));
    }
    static isUserVerifyingPlatformAuthenticatorAvailable() {
      return transport.request("available", {}).then(Boolean, () => false);
    }
    static isConditionalMediationAvailable() {
      return Promise.resolve(false);
    }
    static getClientCapabilities() {
      return Promise.resolve({ conditionalGet: false, conditionalCreate: false, hybridTransport: false });
    }
    static parseCreationOptionsFromJSON(json) {
      return {
        ...json,
        challenge: fromBase64url(json.challenge),
        user: { ...json.user, id: fromBase64url(json.user.id) },
        excludeCredentials: (json.excludeCredentials || []).map((c) => ({ ...c, id: fromBase64url(c.id) })),
      };
    }
    static parseRequestOptionsFromJSON(json) {
      return {
        ...json,
        challenge: fromBase64url(json.challenge),
        allowCredentials: (json.allowCredentials || []).map((c) => ({ ...c, id: fromBase64url(c.id) })),
      };
    }
  }

  function make(Kind, fields) {
    const object = Object.create(Kind.prototype);
    hidden.set(object, fields);
    return object;
  }

  function credentialFrom(json, created) {
    const r = json.response || {};
    const response = created
      ? make(AuthenticatorAttestationResponse, {
          clientDataJSON: fromBase64url(r.clientDataJSON),
          attestationObject: fromBase64url(r.attestationObject),
          authenticatorData: fromBase64url(r.authenticatorData),
          transports: Array.isArray(r.transports) ? r.transports : [],
          publicKey: r.publicKey ? fromBase64url(r.publicKey) : null,
          publicKeyAlgorithm: typeof r.publicKeyAlgorithm === "number" ? r.publicKeyAlgorithm : -1,
        })
      : make(AuthenticatorAssertionResponse, {
          clientDataJSON: fromBase64url(r.clientDataJSON),
          authenticatorData: fromBase64url(r.authenticatorData),
          signature: fromBase64url(r.signature),
          userHandle: r.userHandle ? fromBase64url(r.userHandle) : null,
        });
    return make(PublicKeyCredential, {
      id: json.id,
      rawId: fromBase64url(json.rawId),
      response,
      authenticatorAttachment: json.authenticatorAttachment || null,
      json,
    });
  }

  function failure(error) {
    const name = (error && error.name) || "NotAllowedError";
    const message = (error && error.message) || "The operation either timed out or was not allowed.";
    return name === "TypeError" ? new TypeError(message) : new DOMException(message, name);
  }

  let next = 1;
  function ceremony(kind, publicKey, signal) {
    if (signal && signal.aborted) {
      return Promise.reject(signal.reason !== undefined ? signal.reason : new DOMException("The operation was aborted.", "AbortError"));
    }
    let payload;
    try {
      payload = kind === "create" ? encodeCreate(publicKey) : encodeGet(publicKey);
    } catch (error) {
      return Promise.reject(error instanceof TypeError ? error : new TypeError(String(error)));
    }
    const id = next++;
    return new Promise((resolve, reject) => {
      let settled = false;
      const onAbort = () => {
        if (settled) return;
        settled = true;
        transport.request("cancel", { id }).catch(() => {});
        reject(signal.reason !== undefined ? signal.reason : new DOMException("The operation was aborted.", "AbortError"));
      };
      if (signal) signal.addEventListener("abort", onAbort, { once: true });
      transport.request(kind, { id, publicKey: payload }).then(
        (answer) => {
          if (settled) return;
          settled = true;
          if (signal) signal.removeEventListener("abort", onAbort);
          resolve(credentialFrom(answer, kind === "create"));
        },
        (error) => {
          if (settled) return;
          settled = true;
          if (signal) signal.removeEventListener("abort", onAbort);
          reject(failure(error));
        }
      );
    });
  }

  const container = global.navigator && global.navigator.credentials;
  const original = container
    ? { create: container.create && container.create.bind(container), get: container.get && container.get.bind(container) }
    : {};
  const credentials = container || {};
  Object.defineProperty(credentials, "create", {
    configurable: true,
    value: function create(options) {
      if (options && options.publicKey) return ceremony("create", options.publicKey, options.signal);
      return original.create ? original.create(options) : Promise.reject(new DOMException("Not supported", "NotSupportedError"));
    },
  });
  Object.defineProperty(credentials, "get", {
    configurable: true,
    value: function get(options) {
      if (options && options.publicKey) {
        if (options.mediation === "conditional") {
          return Promise.reject(new DOMException("Conditional mediation is not supported.", "NotSupportedError"));
        }
        return ceremony("get", options.publicKey, options.signal);
      }
      return original.get ? original.get(options) : Promise.reject(new DOMException("Not supported", "NotSupportedError"));
    },
  });
  if (!container && global.navigator) {
    Object.defineProperty(global.navigator, "credentials", { configurable: true, value: credentials });
  }
  for (const [name, Kind] of Object.entries({
    PublicKeyCredential,
    AuthenticatorResponse,
    AuthenticatorAttestationResponse,
    AuthenticatorAssertionResponse,
  })) {
    Object.defineProperty(global, name, { configurable: true, writable: true, value: Kind });
  }
  Object.defineProperty(global, "__velocityWebAuthn", { value: true });
})(globalThis, globalThis.__velocityWebAuthnTransport);
