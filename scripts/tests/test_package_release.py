import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile


SCRIPT = Path(__file__).resolve().parents[1] / 'package-release.py'
RUNTIME = (
    'DeskSend.exe', 'deskflow-core.exe', 'Qt6Core.dll', 'Qt6Gui.dll', 'Qt6Widgets.dll',
    'Qt6Network.dll', 'Qt6Svg.dll', 'libcrypto-3-x64.dll', 'libssl-3-x64.dll', 'plugins/platforms/qwindows.dll',
)


class PortablePackageTests(unittest.TestCase):
    def package(self, root, *, omit=None, empty=None):
        archive = root / 'windows.zip'
        with zipfile.ZipFile(archive, 'w') as package:
            for name in RUNTIME:
                if name != omit:
                    package.writestr('DeskSend/' + name, b'' if name == empty else b'fixture')
        cli = root / 'localsend-cli.exe'
        cli.write_bytes(b'fixture')
        subprocess.run([sys.executable, SCRIPT, '--write-provenance', 'windows', 'x64',
                        root / 'BUILD_PROVENANCE.json', archive, cli], check=True)
        return subprocess.run([sys.executable, SCRIPT, '--deskflow-zip', archive, '--localsend-exe', cli,
                               '--build-commit', 'HEAD', '--out', root / 'out'], capture_output=True)

    def test_missing_or_empty_runtime_is_rejected_before_extraction(self):
        for case in ({'omit': 'plugins/platforms/qwindows.dll'}, {'empty': 'Qt6Core.dll'}):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                result = self.package(root, **case)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(next(iter(case.values())).encode(), result.stderr)
                self.assertEqual(list((root / 'out').iterdir()), [])

    def test_complete_runtime_is_in_manifest(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            result = self.package(root)
            self.assertEqual(result.returncode, 0, result.stderr)
            with zipfile.ZipFile(next((root / 'out').glob('*-windows-x64.zip'))) as package:
                manifest, = [name for name in package.namelist() if name.endswith('/desksend-build.json')]
                files = json.loads(package.read(manifest))['files']
                self.assertTrue(set(RUNTIME + ('localsend-cli.exe',)).issubset(files))
