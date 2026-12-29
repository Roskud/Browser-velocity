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
    wrote_sig = False
    try:
        if args.mode == "sign":
            if os.path.lexists(sig):
                raise ValueError("unexpected signature in staging")
            if not seed and not public:
                print("Release signing not configured. No signature generated.")
                return 0
            if not seed or not public:
                raise ValueError("both signing seed and public key are required")
            if sums.is_symlink() or not sums.is_file():
                raise ValueError("checksum list must be a regular file")
            from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

            payload = sums.read_bytes()
            if not payload:
                raise ValueError("empty checksum list")
            signature = Ed25519PrivateKey.from_private_bytes(key_bytes(seed)).sign(payload)
            verify(payload, signature, public)
            with sig.open("xb") as out:
                wrote_sig = True
                out.write(signature)
        if sums.is_symlink() or not sums.is_file() or sig.is_symlink() or not sig.is_file():
            raise ValueError("checksum list and signature must be regular files")
        verify(sums.read_bytes(), sig.read_bytes(), public)
    except Exception:
        if wrote_sig:
            try:
                sig.unlink(missing_ok=True)
            except OSError:
                pass
        # Never echo key material, decoded buffers or exception context into CI.
        print("Ed25519 operation failed. Check keys, dependency and release files.", file=sys.stderr)
        return 1
    print("Verified raw Ed25519 signature over SHA256SUMS.txt")
    return 0


if __name__ == "__main__":
    sys.exit(main())
