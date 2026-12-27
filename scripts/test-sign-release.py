"""Run with python scripts/test-sign-release.py. All keys are ephemeral."""
import base64
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


def encode(raw):
    return base64.b64encode(raw).decode("ascii")


class Signing(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.directory = Path(tmp.name)
        self.sums = self.directory / "SHA256SUMS.txt"
        self.sums.write_bytes(b"0" * 64 + b"  sample.zip\r\n")
        self.sig = self.directory / "SHA256SUMS.txt.sig"
        self.seed = os.urandom(32)
        self.key = Ed25519PrivateKey.from_private_bytes(self.seed).public_key()
        self.public = encode(self.key.public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw))

    def invoke(self, mode, seed="", public="", code=0):
        proc = subprocess.run([sys.executable, "-I", str(Path(__file__).with_name("sign-release.py")), mode, str(self.directory)],
                              env=dict(os.environ, VELOCITY_ED25519_SEED=seed, VELOCITY_ED25519_PUBLIC=public),
                              capture_output=True, text=True)
        if seed:
            self.assertNotIn(seed, proc.stdout + proc.stderr)
        self.assertEqual(proc.returncode, code, proc.stderr)

    def test_unconfigured_and_missing(self):
        self.invoke("sign")
        self.assertFalse(self.sig.exists())
        self.invoke("verify", public=self.public, code=1)
        self.invoke("sign", public=self.public, code=1)

    def test_wrong_and_malformed_keys(self):
        for seed in [encode(os.urandom(32)), "not-base64", encode(os.urandom(31))]:
            self.invoke("sign", seed, self.public, 1)
            self.assertFalse(self.sig.exists())
        self.invoke("sign", encode(self.seed), code=1)

    def test_exact_bytes_corruption_and_stale_output(self):
        self.invoke("sign", encode(self.seed), self.public)
        sig = self.sig.read_bytes()
        self.assertEqual(len(sig), 64)
        self.key.verify(sig, self.sums.read_bytes())
        self.invoke("verify", public=self.public)
        self.invoke("sign", code=1)
        self.invoke("sign", encode(self.seed), self.public, 1)
        for bad in [sig[:-1], bytes([sig[0] ^ 1]) + sig[1:], sig + b"\n"]:
            self.sig.write_bytes(bad)
            self.invoke("verify", public=self.public, code=1)
        self.sig.write_bytes(sig)
        self.sums.write_bytes(self.sums.read_bytes().replace(b"\r\n", b"\n"))
        self.invoke("verify", public=self.public, code=1)


if __name__ == "__main__":
    unittest.main()
