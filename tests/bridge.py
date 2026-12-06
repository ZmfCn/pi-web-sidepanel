"""Exercise the built binaries using an isolated HOME and a fake Chrome native port."""
import json
import os
from pathlib import Path
import select
import signal
import struct
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
DAEMON = ROOT / 'target/debug/browser-chatd'
CLI = ROOT / 'target/debug/browser-chat'
ORIGIN = 'chrome-extension://dacbjclpcfigfphojnokdmfcdjlnhmnm/'


def read_frame(process):
    assert select.select([process.stdout], [], [], 8)[0], 'Native Host did not respond'
    header = process.stdout.read(4)
    assert len(header) == 4, ('Native Host closed', process.poll())
    length, = struct.unpack('=I', header)
    return json.loads(process.stdout.read(length))


def send_frame(process, value):
    frame = json.dumps(value).encode()
    process.stdin.write(struct.pack('=I', len(frame)) + frame)
    process.stdin.flush()


class Bridge(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.TemporaryDirectory(dir='/tmp')
        self.addCleanup(self.root.cleanup)
        self.env = {**os.environ, 'HOME': self.root.name}

    def spawn(self, exe, *args):
        process = subprocess.Popen([exe, *args], env=self.env, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0)

        def cleanup():
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)
            for pipe in (process.stdin, process.stdout, process.stderr):
                pipe.close()
        self.addCleanup(cleanup)
        return process

    def run_cli(self, *args):
        return self.cli_result(self.spawn(CLI, *args))

    def cli_result(self, process):
        out, err = process.communicate(timeout=8)
        self.assertEqual(err, b'')
        result = json.loads(out)
        self.assertEqual(process.returncode, 1 if 'error' in result else 0)
        return result

    def start(self):
        daemon = self.spawn(DAEMON, 'serve')
        self.assertTrue(select.select([daemon.stderr], [], [], 5)[0])
        self.assertIn(b'browser-chatd ready', daemon.stderr.readline())
        return daemon

    def attach(self):
        host = self.spawn(DAEMON, ORIGIN)
        self.assertEqual(read_frame(host), {'type': 'ready', 'version': 1})
        self.assertEqual(self.run_cli('status'), {'service': True, 'panel': True})
        return host

    def stop(self, daemon):
        daemon.send_signal(signal.SIGTERM)
        self.assertEqual(daemon.wait(timeout=5), 0)
        self.assertFalse((Path(self.root.name) / '.browser-chat-sidepanel/run.sock').exists())

    def test_native_host_install_and_uninstall_preserve_legacy(self):
        directory = Path(self.root.name) / 'Library/Application Support/Google/Chrome/NativeMessagingHosts'
        directory.mkdir(parents=True)
        legacy = directory / 'io.pi_web_sidepanel.browser.json'
        legacy.write_text('legacy host remains unchanged')
        result = subprocess.run([DAEMON, 'install-native-host'], env=self.env, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = directory / 'io.browser_chat_sidepanel.browser.json'
        data = json.loads(manifest.read_text())
        self.assertEqual(data['name'], 'io.browser_chat_sidepanel.browser')
        self.assertEqual(data['allowed_origins'], [ORIGIN])
        self.assertEqual(Path(data['path']), DAEMON.resolve())
        self.assertEqual(legacy.read_text(), 'legacy host remains unchanged')
        result = subprocess.run([DAEMON, 'uninstall-native-host'], env=self.env, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(manifest.exists())
        self.assertEqual(legacy.read_text(), 'legacy host remains unchanged')

    def test_native_transport_and_reconnect(self):
        self.assertEqual(self.run_cli('status')['error']['code'], 'SERVICE_UNAVAILABLE')
        self.assertEqual(self.run_cli('page', 'text', 'extra')['error']['code'], 'USAGE')
        service = self.start()
        self.assertEqual(self.run_cli('status'), {'service': True, 'panel': False})
        self.assertEqual(self.run_cli('page', 'text')['error']['code'], 'NO_PANEL')
        host = self.attach()
        extra = self.spawn(DAEMON, ORIGIN)
        self.assertEqual(read_frame(extra)['output']['error']['code'], 'PANEL_TAKEN')
        pending = self.spawn(CLI, 'page', 'text')
        request = read_frame(host)
        self.assertEqual((request['type'], request['operation']), ('read', 'text'))
        self.assertEqual(self.run_cli('page', 'selection')['error']['code'], 'BUSY')
        page = {'title': 'Fixture', 'url': 'https://example.test/', 'text': 'Example paragraph', 'truncated': False}
        send_frame(host, {'id': request['id'], 'result': {'type': 'page', 'page': page}})
        self.assertEqual(self.cli_result(pending), page)
        self.stop(service)
        self.assertEqual(host.wait(timeout=5), 0)
        self.start()
        self.attach()

    def test_cancel_on_disconnect_and_timeout(self):
        self.start()
        host = self.attach()
        pending = self.spawn(CLI, 'page', 'text')
        old = read_frame(host)['id']
        pending.kill()
        pending.wait(timeout=5)
        self.assertEqual(read_frame(host), {'type': 'cancel', 'id': old})
        pending = self.spawn(CLI, 'page', 'selection')
        current = read_frame(host)['id']
        send_frame(host, {'id': old, 'result': {'type': 'error', 'code': 'NO_SELECTION'}})
        self.assertEqual(self.cli_result(pending)['error']['code'], 'TIMEOUT')
        self.assertEqual(read_frame(host), {'type': 'cancel', 'id': current})


if __name__ == '__main__':
    unittest.main()
