// Reading a proxy written as one line, as providers hand them out:
//
//   login:password@host:port            user:pass@dc03.steelproxy.com:3072
//   scheme://login:password@host:port   socks5://user:pass@198.51.100.4:1080
//   host:port:login:password            dc03.steelproxy.com:3072:user:pass
//   host:port@login:password            (the same, the other way round)
//   host:port, scheme://host:port       [2001:db8::1]:8080
//
// The login and the password are told apart from the address by the LAST
// "@" (a password may hold "@"), the login from the password by the FIRST
// ":" (a password may hold ":"), and the host from the port by the LAST ":"
// (IPv6 addresses are written in brackets). A login or password written
// percent-encoded (`p%40ss`) is decoded.
//
// A pure function, without a page around: the interface tests check it.

/** The types a scheme names; null for a type the browser has not (SOCKS4). */
const SCHEMES = {
  http: "http",
  https: "https",
  socks: "socks5",
  socks5: "socks5",
  socks5h: "socks5",
  socks4: null,
  socks4a: null,
};

const HOST_NAME = /^(?=.{1,253}$)[\p{L}\p{N}_](?:[\p{L}\p{N}_-]*[\p{L}\p{N}_])?(?:\.[\p{L}\p{N}_](?:[\p{L}\p{N}_-]*[\p{L}\p{N}_])?)*\.?$/u;
const IPV6 = /^[0-9a-f:.]+(?:%[\w.-]+)?$/i;

/** A host that is surely an address: a name with a dot, an IP, localhost. */
function surelyHost(host) {
  return host.includes(".") || host.includes(":") || host.toLowerCase() === "localhost";
}

function decode(text) {
  if (!/%[0-9a-f]{2}/i.test(text)) return text;
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

function parsePort(text) {
  if (!/^\d{1,5}$/.test(text)) return null;
  const port = Number(text);
  return port >= 1 && port <= 65535 ? port : null;
}

/** `host:port` (IPv6 in brackets) as `{ host, port }`, or null. */
export function parseHostPort(text) {
  const value = text.trim();
  if (value.startsWith("[")) {
    const close = value.indexOf("]");
    if (close < 0 || value[close + 1] !== ":") return null;
    const host = value.slice(1, close);
    const port = parsePort(value.slice(close + 2));
    if (!host.includes(":") || !IPV6.test(host) || port === null) return null;
    return { host, port };
  }
  const at = value.lastIndexOf(":");
  if (at <= 0) return null;
  const host = value.slice(0, at);
  const port = parsePort(value.slice(at + 1));
  if (port === null || !HOST_NAME.test(host)) return null;
  return { host, port };
}

/** "login:password" (the password may hold ":") as `{ username, password }`. */
function parseAuth(text) {
  const colon = text.indexOf(":");
  const username = colon < 0 ? text : text.slice(0, colon);
  const password = colon < 0 ? "" : text.slice(colon + 1);
  if (!username) return null;
  return { username: decode(username), password: decode(password) };
}

/**
 * A proxy of one line, or null when the text is not one. The result:
 * `{ scheme, kind, host, port, username, password }` - `scheme` as written
 * (or null), `kind` the browser's type for it (null when none was written
 * or the browser has no such type), `username`/`password` null when the
 * line gives none.
 */
export function parseProxyLine(text) {
  const lines = String(text ?? "")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  if (lines.length !== 1) return null;
  let rest = lines[0];
  if (/\s/.test(rest)) return null;

  let scheme = null;
  const schemed = /^([a-z][a-z0-9+.-]*):\/\//i.exec(rest);
  if (schemed) {
    scheme = schemed[1].toLowerCase();
    if (!(scheme in SCHEMES)) return null;
    rest = rest.slice(schemed[0].length);
  }
  // "host:port/" as some lists write it.
  rest = rest.replace(/\/+$/, "");
  // A "/" may be in a password; in the address it is refused by the
  // reading of host:port itself.
  if (!rest) return null;
  const kind = scheme ? SCHEMES[scheme] : null;
  const result = (address, auth) => ({
    scheme,
    kind,
    host: address.host,
    port: address.port,
    username: auth ? auth.username : null,
    password: auth ? auth.password : null,
  });

  const at = rest.lastIndexOf("@");
  if (at >= 0) {
    const before = rest.slice(0, at);
    const after = rest.slice(at + 1);
    const address = parseHostPort(after);
    // host:port@login:password - told by the address on the left (a
    // password of digits makes "login:1234" look like an address too).
    const first = before.includes("@") ? null : parseHostPort(before);
    if (first && (!address || (surelyHost(first.host) && !surelyHost(address.host)))) {
      const auth = parseAuth(after);
      if (auth) return result(first, auth);
    } else if (address) {
      const auth = parseAuth(before);
      if (auth) return result(address, auth);
    }
    // Neither: an "@" of the password of "host:port:login:password".
  }

  const plain = parseHostPort(rest);
  if (plain) return result(plain, null);

  // [IPv6]:port:login:password
  if (rest.startsWith("[")) {
    const close = rest.indexOf("]");
    const portEnd = rest.indexOf(":", close + 2);
    if (close < 0 || portEnd < 0) return null;
    const address = parseHostPort(rest.slice(0, portEnd));
    const auth = parseAuth(rest.slice(portEnd + 1));
    return address && auth ? result(address, auth) : null;
  }
  const parts = rest.split(":");
  if (parts.length < 4) return null;
  // host:port:login:password (the password may hold ":")
  const address = parseHostPort(`${parts[0]}:${parts[1]}`);
  // login:password:host:port
  const swapped = parts.length === 4 ? parseHostPort(`${parts[2]}:${parts[3]}`) : null;
  if (swapped && (!address || (surelyHost(swapped.host) && !surelyHost(address.host)))) {
    const auth = parseAuth(`${parts[0]}:${parts[1]}`);
    return auth ? result(swapped, auth) : null;
  }
  if (!address) return null;
  const auth = parseAuth(parts.slice(2).join(":"));
  return auth ? result(address, auth) : null;
}
