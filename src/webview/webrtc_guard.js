// Velocity: WebRTC kept to the proxy.
//
// Runs in every document of a network context where WebRTC must not send
// UDP around the proxy - a mandatory proxy, a tab bound to a proxy, or the
// user's own choice. The engine's switch for that policy
// (--force-webrtc-ip-handling-policy) is not honoured by WebView2: the
// self-test caught a call in a tab bound to a proxy gathering a UDP host
// candidate and sending STUN straight to the server, which would tell it
// the real address. So a call here may use only TURN servers over TCP or
// TLS, which the engine reaches through the proxy, and only relay
// candidates: no STUN server, no UDP, no host candidate. A call without
// such a server makes no connection, rather than one around the proxy.
(() => {
  "use strict";
  const Native = window.RTCPeerConnection;
  if (typeof Native !== "function" || Native.__velocityKeptToProxy) return;

  // turn:host?transport=tcp and turns:host are TCP; plain turn: is UDP.
  const throughProxy = (url) =>
    typeof url === "string" &&
    (/^turns:/i.test(url.trim()) || (/^turn:/i.test(url.trim()) && /[?&]transport=tcp(?:&|$)/i.test(url)));

  const servers = (list) =>
    (Array.isArray(list) ? list : [])
      .map((server) => {
        if (!server || typeof server !== "object") return null;
        const given = server.urls !== undefined ? server.urls : server.url;
        const urls = (Array.isArray(given) ? given : [given]).filter(throughProxy);
        if (!urls.length) return null;
        const kept = { urls };
        if (server.username !== undefined) kept.username = server.username;
        if (server.credential !== undefined) kept.credential = server.credential;
        return kept;
      })
      .filter(Boolean);

  const kept = (configuration) => {
    const given = configuration && typeof configuration === "object" ? configuration : {};
    return Object.assign({}, given, { iceServers: servers(given.iceServers), iceTransportPolicy: "relay" });
  };

  function RTCPeerConnection(configuration, ...rest) {
    if (!new.target) throw new TypeError("Failed to construct 'RTCPeerConnection': Please use the 'new' operator.");
    return Reflect.construct(Native, [kept(configuration), ...rest], new.target);
  }
  RTCPeerConnection.prototype = Native.prototype;
  Object.setPrototypeOf(RTCPeerConnection, Native);
  Object.defineProperty(RTCPeerConnection, "__velocityKeptToProxy", { value: true });

  const setConfiguration = Native.prototype.setConfiguration;
  if (typeof setConfiguration === "function") {
    Object.defineProperty(Native.prototype, "setConfiguration", {
      value: function setConfiguration_(configuration) {
        return setConfiguration.call(this, kept(configuration));
      },
      writable: true,
      configurable: true,
    });
  }

  for (const name of ["RTCPeerConnection", "webkitRTCPeerConnection"]) {
    if (name in window) {
      Object.defineProperty(window, name, { value: RTCPeerConnection, writable: true, configurable: true });
    }
  }
})();
