"""Sign or verify the exact bytes consumed by Velocity's Rust updater."""
import argparse
import base64
import os
from pathlib import Path
import sys


def key_bytes(encoded):
    raw = base64.b64decode(encoded, validate=True)
    if len(raw) != 32:
        raise ValueError("expected 32 bytes")
    return raw


def verify(payload, signature, public_key):
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey

    if len(signature) != 64:
        raise ValueError("expected raw Ed25519 signature")
    Ed25519PublicKey.from_public_bytes(key_bytes(public_key)).verify(signature, payload)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=["sign", "verify"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args(argv)
    sums = args.directory / "SHA256SUMS.txt"
    sig = args.directory / "SHA256SUMS.txt.sig"
    seed = os.environ.get("VELOCITY_ED25519_SEED", "")
    public = os.environ.get("VELOCITY_ED25519_PUBLIC", "")
    try:
        if args.mode == "sign":
            if os.path.lexists(sig):
                raise ValueError("unexpected signature in staging")
            if not seed and not public:
                print("Release signing not configured. No signature generated.")
                return 0
            from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

            payload = sums.read_bytes()
            if not payload:
                raise ValueError("empty checksum list")
            signature = Ed25519PrivateKey.from_private_bytes(key_bytes(seed)).sign(payload)
            verify(payload, signature, public)
            with sig.open("xb") as out:
                out.write(signature)
        verify(sums.read_bytes(), sig.read_bytes(), public)
    except Exception:
        # Never echo key material, decoded buffers or exception context into CI.
        print("Ed25519 operation failed. Check keys, dependency and release files.", file=sys.stderr)
        return 1
    print("Verified raw Ed25519 signature over SHA256SUMS.txt")
    return 0


if __name__ == "__main__":
    sys.exit(main())
