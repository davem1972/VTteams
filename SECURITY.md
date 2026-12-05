# Security policy

## Reporting a vulnerability

Please report security problems privately, not in a public issue. Use the repository's **Security** tab and choose
**Report a vulnerability** (GitHub private vulnerability reporting). Include:

- what the problem is and which part is affected (`vtteams` or the `teams-client` library, and the file or function if you
  know it);
- how to reproduce it, or a description of what an attacker needs;
- what an attacker gains.

Never include real tokens, refresh tokens, message content or other people's data in a report. If you need to show what a
service returned, run vtteams with `--record-shapes DIR`: it writes only the masked structure of each exchange (no tokens,
names or message text) and the directory can be shared.

This is a volunteer-maintained project. Reports are read and answered on a best-effort basis; there is no guaranteed
response time. Please allow a reasonable period to fix a problem before disclosing it publicly.

## Supported versions

Only the latest commit on the default branch is supported. The project has not made a release.

## What is in scope

- The `vtteams` binary and the `teams-client` library in this repository.
- Anything that lets a remote party (another chat participant, or a service response) crash or freeze the client,
  inject terminal control sequences, make credentials leave their own service, or read local files.
- Anything that exposes stored credentials (`token.json`, `teams-session.json`, the browser profile) to another user.

## Known limitations

These are documented behaviour, not vulnerabilities:

- **The Teams sign-in browser has an unauthenticated debugging port** on the loopback interface while it is open, so other
  users of the same computer can reach it. Do not use the Teams sign-in on a shared computer. The Graph sign-in does
  not use a debugging port.
- **The Teams web API (`--teams`) is unofficial and unsanctioned** (see the README's disclaimer). Microsoft has not
  published or approved it, and vtteams presents itself to it as Microsoft's own Teams web client. It is used at the user's
  own risk and may be blocked, changed or breach an organisation's policies. Reports of a tenant blocking it, or of
  Microsoft changing it, are not vulnerabilities. The official, supported way is Microsoft Graph.
- Stored sign-ins and the start-up cache are encrypted with a key kept in the operating system's credential store
  (Windows Credential Manager, the macOS Keychain, or the Linux Secret Service). This protects copies of the files:
  backups, roaming profiles, other accounts. It does not protect against other programs running as the same user. The
  browser profile used by the Teams web sign-in and the log are not encrypted. `credentials = file` keeps the older
  plain-text files, readable by their owner only (mode 0700 directories and 0600 files on Unix; the per-user
  `%APPDATA%` permissions on Windows).

## Post-quantum cryptography

Two different risks get called "post-quantum". The first is that someone records encrypted traffic today and decrypts
it later, once a quantum computer or a new attack on elliptic curves exists. The second is that signatures, such as
those on certificates and tokens, can be forged later. A client can do something about the first now, by choosing how it
agrees keys. The second depends on what the services issue, and a client cannot change that. This section covers both,
and does not depend on which attack arrives first.

**What vtteams does.** Every TLS connection vtteams makes (Graph, the Teams web API, pictures and files, the push
channel) offers the hybrid key exchange X25519MLKEM768 first, then X25519 and the NIST curves. A hybrid exchange
combines a classical exchange with ML-KEM-768, so a recording stays unreadable unless both are broken. The
cryptography is AWS-LC (through `aws-lc-rs` and `rustls`), chosen because `ring` has no ML-KEM. The operating system
still decides which certificates are trusted. A server that does not know the hybrid group picks another, and the
connection goes on. There is no setting to require the hybrid group, because that would stop vtteams reaching
Microsoft today. Instead the log (`vtteams.log`) says, once for each host and key exchange in a run, when a connection
ended up with one that has no post-quantum part ("a TLS connection to graph.microsoft.com used the key exchange
secp384r1, which is not post-quantum"). When a service accepts the hybrid group, the line for its host stops
appearing. The host is the one the request was for; behind a proxy it may be the proxy's.

**What the services do.** The Microsoft hosts vtteams uses (Graph, the sign-in service, the Teams web and chat hosts and
Substrate) did not select the hybrid group when measured, and chose P-384 (`secp384r1`) over X25519 whether or not the
hybrid was offered first. So vtteams's traffic to Microsoft was P-384 before and is P-384 now. It will use the hybrid
group when a service accepts it, with no change on your side. `cargo test -p teams-client which_key_exchange --
--ignored --nocapture` repeats the measurement against the real hosts, with a host that accepts the hybrid group as a
control. Another network, region or edge may answer differently.

**What vtteams cannot change.**

- The certificates the services present, and the signatures on tokens, are Microsoft's. They use RSA and elliptic
  curves, and vtteams verifies them with the operating system's validator. A post-quantum signature on a service's
  certificate or token is something only that service can introduce.
- The Teams web sign-in drives your own Edge or Chrome. That browser's TLS, and the page's own cryptography, are the
  browser's.
- Tokens travel inside the TLS connection, so a recording of a connection whose key exchange is later broken would
  contain them. How long a token stays valid is Microsoft's choice. The hybrid group is vtteams's part.

**What vtteams keeps on your computer.** The stored sign-in and the start-up cache are sealed with XChaCha20-Poly1305
under a random 256-bit key held in the operating system's credential store. It uses no asymmetric cryptography, so
there is nothing in it for Shor's algorithm to break, and a 256-bit symmetric key still leaves about 128 bits of
security against Grover's. It is not on the list of algorithms in the NSA's CNSA 2.0 (which names AES-256), and
vtteams does not switch it to meet that list.

**Standards.** vtteams is not a national security system product and does not claim to meet CNSA 2.0. In particular it
offers ML-KEM-768 in a hybrid, not the ML-KEM-1024 that CNSA 2.0 asks for, and its default offer includes classical
groups on their own. Someone who needs those properties should treat the services' own support as the limit: a
client cannot make a connection stronger than the server allows.

A report that a service does not support post-quantum algorithms is not a vulnerability in vtteams. A report that
vtteams offers or accepts a weaker algorithm than the services need, or that it can be made to downgrade, is in
scope.

## Security design

The README's *Security notes* section describes what the client protects and the limits it enforces. `AGENTS.md`
records the conventions the code follows (typed errors, remote text always passed through `clean`, credentials sent
only to their own service, no redirects, bounded decoding).

