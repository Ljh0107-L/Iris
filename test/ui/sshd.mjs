// A temporary SSH server on this computer: this user's own sshd process with
// its own keys, configuration and known_hosts in a throwaway folder. Nothing
// under ~/.ssh is read or written.
import { execFileSync, spawn } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { connect, createServer } from 'node:net';
import { userInfo } from 'node:os';
import { join } from 'node:path';

const freePort = () => new Promise(resolve => {
  const server = createServer().listen(0, '127.0.0.1', () => { const { port } = server.address(); server.close(() => resolve(port)); });
});
const reachable = port => new Promise(resolve => {
  const socket = connect(port, '127.0.0.1', () => { socket.destroy(); resolve(true); });
  socket.on('error', () => resolve(false));
});

export async function sshHost() {
  const dir = realpathSync(mkdtempSync('/tmp/iris-ssh-'));
  const at = name => join(dir, name);
  for (const key of ['hostkey', 'userkey']) execFileSync('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-f', at(key)]);
  copyFileSync(at('userkey.pub'), at('authorized_keys'));
  mkdirSync(at('project/reports'), { recursive: true });
  const port = await freePort();
  writeFileSync(at('sshd_config'), `Port ${port}
ListenAddress 127.0.0.1
HostKey ${at('hostkey')}
AuthorizedKeysFile ${at('authorized_keys')}
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
PidFile ${at('sshd.pid')}
AllowTcpForwarding yes
`);
  writeFileSync(at('ssh_config'), `Host testbox
  HostName 127.0.0.1
  Port ${port}
  User ${userInfo().username}
  IdentityFile ${at('userkey')}
  IdentitiesOnly yes
  IdentityAgent none
  UserKnownHostsFile ${at('known_hosts')}
  GlobalKnownHostsFile /dev/null
  StrictHostKeyChecking accept-new
Host deadbox
  HostName 127.0.0.1
  Port 1
  User nobody
`);
  let server = null;
  const host = {
    dir, project: at('project'), data: at('remote-data'), config: at('ssh_config'),
    async start() {
      server = spawn('/usr/sbin/sshd', ['-D', '-f', at('sshd_config'), '-E', at('sshd.log')], { stdio: 'ignore' });
      for (let i = 0; i < 100; i++) {
        if (await reachable(port)) return;
        await new Promise(resolve => setTimeout(resolve, 50));
      }
      throw new Error('sshd did not start');
    },
    /** The network goes away: no new connections, and the open ones end. */
    cut() {
      server?.kill('SIGKILL');
      server = null;
      try { execFileSync('pkill', ['-9', '-f', '--', `ssh -F ${at('ssh_config')}`]); } catch { /* none open */ }
    },
    close() {
      host.cut();
      // The daemon on the "other machine" goes on by design: end it here.
      try { execFileSync('pkill', ['-9', '-f', join(host.data, 'bin/irisd')]); } catch { /* not running */ }
      rmSync(dir, { recursive: true, force: true });
    },
  };
  await host.start();
  return host;
}
