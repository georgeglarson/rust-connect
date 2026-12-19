# One change at a time for addresses and alerts

Approved by George 2026-12-18. OpenProject #223.

## Why

`PUT /computer` takes the address list whole, and each alert whole: what is
left out of an alert goes back to its default. To change one address or one
box, the page and the command line each send a copy of the rest. When the
copy is old (a save that timed out, a failed read, the other of the two
saved meanwhile), what the daemon holds is overwritten.

## Goal

Whoever changes one thing sends that one thing. Nothing sent can undo what
the sender did not know of. Sending it twice does no harm.

Not a goal: changing how the settings are stored, or the D-Bus interface.

## Approaches

- **A, chosen: `PUT /computer` carries single changes.** One way to save, and
  a name and an address still change together. Costs two more fields.
- B: `POST` and `DELETE` on `/computer/addresses`. A second way to save,
  several requests where the command line sends one, and IPv6 addresses with
  a network card (`fe80::7%wlan0`) in a URL.
- C: refuse a save that builds on an old copy. The page would still have to
  read again and retry, which is the part that kept breaking.

## Design

- `add_addresses` and `remove_addresses` in `ComputerChange`, both lists.
  Applied to what is held when the change is made, under the lock that saves
  it: first `addresses` if given, then the removals, then the additions. One
  that is there already is not added again; one that is not there is not
  missed. One in both stays.
- An address to add is checked like those in `addresses`; one bad address
  refuses the whole change.
- In `alerts`, what is left out of an alert stays as it is.
- `addresses` still sets the whole list: KDE's `customDevices` on D-Bus does.
- The page sends what the person did, and keeps no copy of the list or of an
  alert to build on (`computerAddresses`, `keepComputer` and `row.alert` go).
  After a save that failed it still reads what the daemon holds, only to show
  it.
- The command line sends the addresses to add and to remove. It reads the
  list first only to say that one to remove was not there.

An API client that left fields out of an alert to have them reset now keeps
them; the changelog says so.

## Tests

- Daemon: add and remove against what is held; twice; both at once; a bad
  one changes nothing; many at the same time all stay; an alert keeps what
  was left out.
- Page: exactly what is sent for each action; the case CodeRabbit found on
  #185 (an add that timed out but was kept, a failed read, another add).
- Command line: what is sent; the message for one that was not there.
