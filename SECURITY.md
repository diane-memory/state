# Security policy

## Report a vulnerability

Please report it in private, not in a public issue: on GitHub, open the repository's **Security**
tab and choose **[Report a vulnerability](https://github.com/one-state/state/security/advisories/new)**.
Only the maintainers can read what you write there.

It helps to say which version you run (`state version`), on which system, whether it is the local
daemon or a workspace server, what an attacker needs to have, and the steps that show it. Leave out
real keys and private code.

You get an answer in the report itself. Once a repair is released, the advisory is published, and it
names you if you wish.

## Versions

State is young and moves fast: only the [latest release](https://github.com/one-state/state/releases/latest)
gets security repairs. To update, run the install command again and then `state up`.

## What counts

For example:

- an agent, or a token of a workspace, that does what only the human or another role may do, or
  speaks for somebody else's agent;
- reading a workspace, or data of a machine, without the right to it;
- a secret that State stores or sends although [Security and data](docs/security.md) says it is
  redacted;
- text written by one agent that another agent is shown as State's word or the human's;
- a web page that reaches the local daemon;
- a fault in the installer or in how releases are built.

[Security and data](docs/security.md) says who may do what, what leaves your machine, and which
limits are known. One of them: agents run as your own system user, so a program written to dig the
operator key out of its file can do so. That is a limit of the design and no news to us; a way
around the checks that needs no such program is.

Please test on your own machine and your own workspace only.
