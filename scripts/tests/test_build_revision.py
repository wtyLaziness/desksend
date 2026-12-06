from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


MODULE = Path(__file__).resolve().parents[2] / 'deskflow-master/cmake/BuildRevision.cmake'


@unittest.skipUnless(shutil.which('cmake') and shutil.which('git'), 'requires CMake and Git')
class BuildRevisionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / 'deskflow-master'
        self.build = self.root / 'build'
        self.source.mkdir()
        shutil.copyfile(MODULE, self.source / MODULE.name)
        (self.source / 'CMakeLists.txt').write_text(
            'cmake_minimum_required(VERSION 3.24)\nproject(RevisionTest NONE)\n'
            'include(BuildRevision.cmake)\n'
            'file(WRITE "${CMAKE_BINARY_DIR}/revision.txt" "${GIT_SHA_SHORT}")\n',
            encoding='utf-8')

    def configure(self, *args):
        generator = ['-G', 'Ninja'] if shutil.which('ninja') else []
        subprocess.run(['cmake', '-S', self.source, '-B', self.build, *generator, *args], check=True,
                       stdout=subprocess.PIPE)

    def git(self, *args):
        return subprocess.check_output(['git', '-c', 'user.name=Build Test', '-c', 'user.email=test@example.invalid',
                                        '-c', 'commit.gpgSign=false', *args], cwd=self.root, text=True).strip()

    def revision(self):
        return (self.build / 'revision.txt').read_text(encoding='utf-8')

    def test_version_in_source_archive(self):
        self.configure()
        self.assertEqual(self.revision(), '')
        self.configure('-DDESKSEND_BUILD_REVISION=AABBCCDD12345678')
        self.assertEqual(self.revision(), 'aabbccdd')

    def test_nested_source_and_incremental_rebuild(self):
        self.git('init', '--quiet')
        self.git('add', 'deskflow-master')
        self.git('commit', '--quiet', '-m', 'fixture')
        self.configure()
        self.assertEqual(self.revision(), self.git('rev-parse', 'HEAD')[:8])
        self.git('commit', '--quiet', '--allow-empty', '-m', 'next')
        subprocess.run(['cmake', '--build', self.build], check=True, stdout=subprocess.PIPE)
        self.assertEqual(self.revision(), self.git('rev-parse', 'HEAD')[:8])
