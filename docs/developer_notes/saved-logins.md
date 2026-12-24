# Saved logins

Servers added with a password or a pasted key need their secret again for every scan. `src/vault.rs` encrypts it before it is saved.

```mermaid
flowchart LR
  F[Add server form] --> M[Hub memory]
  M -->|encrypt| S[(data folder<br/>servers.json)]
  S -->|decrypt at start| M
  K[(~/.config/diskbroom/key)] --> M
  M -->|password through askpass| SSH[ssh]
  M -->|private key as a file in memory| SSH
```

| What | How |
|---|---|
| Cipher | XChaCha20-Poly1305, a new random 24-byte nonce each time |
| Key | 256 random bits, made at the first start, mode 0600 |
| Encrypted | SSH password, key passphrase, sudo password, private key |
| Tied to | Server id, host, user, port, login type and field. A changed host in `servers.json` makes the password unreadable, so it is not sent there |
| Page and API | Only say whether a secret is saved, never the secret |

## Where the key comes from

1. The file named in `DISKBROOM_KEY_FILE`
2. The systemd credential `diskbroom-key`, for example from `LoadCredentialEncrypted=`, which can be tied to a TPM
3. `$XDG_CONFIG_HOME/diskbroom/key`, normally `~/.config/diskbroom/key`

The key is 64 hex digits. A damaged or unreadable key stops the hub and is never replaced.

If the key is lost, the hub makes a new one, keeps the old list as `servers.json.locked-<time>` and asks for the secrets again. With the old key back in place, that copy can be renamed to `servers.json`.

## Quantum computers

| Part | Safe? |
|---|---|
| Saved secrets | Yes. The best known quantum attack on a 256-bit key still needs about 2^128 steps |
| Recorded SSH traffic | Yes, if both ends have OpenSSH 9.0 or newer, which agree on keys with a hybrid method (`sntrup761x25519` or `mlkem768x25519`). `ssh -v host` shows it as `kex: algorithm` |
| SSH sign-in (Ed25519, RSA) | Not yet in OpenSSH. An attacker needs the quantum computer at the time of the login, recordings do not help |
| HTTPS in front of the hub | Depends on the proxy and the browser |

## Limits

- The hub signs in without asking, so it must be able to read the key. Programs running as the same user, and root, can too. Encryption protects copies: backups, a synced or leaked data folder, a shared `servers.json`.
- A backup of the whole home folder contains the key as well.
- After the update from unencrypted files, old blocks may stay on the disk until they are reused. Change passwords that matter.
- The hub keeps secrets in its memory. `ssh` gets the password through its environment, which the same user and root can see.
- SSH config, an agent or Tailscale SSH need no saved secret at all.

## Checked

`bench/suite/logins.sh` signs in to a throwaway SSH server with a password, a sudo password and a key with a passphrase, then looks for plain text in all saved files. It covers new installs, restarts, updates from unencrypted files, a lost key and a damaged key. Unit tests change every character of an encrypted value and swap fields and hosts.
