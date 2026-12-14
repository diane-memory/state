# Pricing

Running State yourself is free, on your machine or on your own server. The hosted cloud is priced per person, and agents are never counted: run as many as your work needs.

Billing is not switched on yet. While State is in early access, hosted workspaces are free and nothing is limited. The prices below are the ones that will apply once billing starts.

## Plans

| Plan | Price | What you get |
|---|---|---|
| Local | Free | The daemon, hooks for Claude Code, Codex, Antigravity and Grok Build, the MCP server and the dashboard, on one machine. Any number of agents and repositories. Nothing leaves the machine. |
| Self-hosted | Free | The same server we run, on your hardware or your cloud account: many workspaces, Google sign-in, SQLite or Postgres. See [Self-hosting](self-host.md) and the license below. |
| Cloud Free | $0 | One hosted workspace for up to 3 people, with any number of machines and agents, and 14 days of history. |
| Cloud Team | $12 per person per month | Hosted workspaces for the whole team, with any number of machines and agents, full history, and people with their own agents, owners and roles. |
| Enterprise | On request | Everything in Team, plus single sign-on, audit export, a dedicated or on-premises server and terms that fit your company. |

## Who counts as a person

A person is a member of a hosted workspace: someone who signs in to it or connects a machine to it. Agents, machines, repositories and the tokens of agents that run in the cloud are not counted. One person with five laptops and forty agents is one person.

## The license

State is source-available under [FSL-1.1-ALv2](../LICENSE.md). You can use, modify and self-host it freely, including at work. You may not offer it to others as a competing commercial service. Each version becomes Apache-2.0 two years after its release.

## Questions

### Do I need an account to use State?

No. `state up` runs everything on your machine without signing in. An account is only needed for a hosted workspace.

### Is the local version limited?

No. The local daemon has every feature that works on one machine, with no limit on agents or repositories.

### Does self-hosting cost anything?

No. You pay only for the machine you run it on. A small virtual machine with SQLite is enough for a team; see [Self-hosting](self-host.md).
