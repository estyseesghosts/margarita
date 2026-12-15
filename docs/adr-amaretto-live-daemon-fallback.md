# Amaretto Live Daemon Fallback

A saved Amaretto profile whose socket does not answer a hello
probe falls back to the live daemon at the default socket, under
the saved profile's own identity. This records that behavior as
the exception PROJECT-RULES rule 2 requires, with the alternatives
that were rejected and the way back if the exception stops paying.

## Context

Rule 2 says Margarita never falls back to another server when a
captured target is stale. Storage, pins, and drafts are recorded
per server identity, so quietly attaching to a different daemon
can apply one daemon's state to another.

The fallback exists for one situation. A saved Amaretto profile
names the daemon socket it was created against. That daemon can
stop (a machine reboot, a crashed process, a stale socket file)
while a daemon is in fact running at the default socket. Refusing
to start then bricks every saved Amaretto profile until the user
edits or re-pairs it, even though the thing they want to talk to
is right there.

## Decision

When the saved socket does not answer an Amaretto hello within
`PROBE_TIMEOUT` (2 seconds, header and payload under one
deadline), startup attaches to the live daemon at the default
socket instead. It keeps the saved profile's server identity.
It never overwrites or deletes the saved profile. It shows a
one-line notice naming both sockets, so the switch is disclosed
at startup rather than silent.

The live socket must itself answer an Amaretto hello. A socket
file that accepts nothing, or a listener that does not speak the
hello protocol, is not a fallback.

## Alternatives rejected

Refusing and naming both sockets was the main alternative. It is
cleaner against rule 2. It also turns every dead saved socket
into a dead end: the user gets an error and no session, while a
working daemon sits at the default socket. The notice plus the
identity carry-over were judged the better trade for a local,
single-user daemon, where the saved and default sockets are
normally the same daemon seen across a restart.

Re-keying the fallback under the live daemon's deterministic
identity (the discovered-daemon scheme) was also rejected. It
would orphan the saved profile's pins and drafts, which are
recorded under the saved identity and are exactly what the user
expects to still be there after the daemon restarts.

## Tradeoffs

A busy saved daemon that crosses the 2-second probe window is
misread as dead, and startup switches to the default daemon
under the saved identity. The notice names both sockets, which
bounds the confusion, but state recorded for the saved daemon
can land on a different one. That is the accepted cost, and it
is why the probe window is generous and why the hello must
prove the listener is an Amaretto daemon at this build's
protocol version.

## Rollback

Delete `live_daemon_fallback` and its call site. A saved
Amaretto profile whose socket does not answer then resolves
exactly as stored, and startup fails at dial time against the
saved socket. Nothing persisted changes shape, so the rollback
needs no migration. The tests that assert the fallback
(`a_dead_saved_amaretto_socket_falls_back_to_the_live_daemon`
and its neighbours in `src/startup.rs`) go with it.

## Tests

`src/startup.rs` covers the contract: a live saved socket is
used with no notice, a dead saved socket falls back with both
sockets named and the live socket probed once, a dead socket
with no live daemon keeps the saved profile, and a stale socket
file is not a fallback. The probe deadline test covers the
one-deadline bound the fallback relies on not to misread a slow
daemon as dead.
