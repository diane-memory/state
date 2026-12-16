# Pricing

Every agent is free: run as many as your work needs, on any plan. State costs nothing on your machine or your own server. You pay for the hosted cloud: a small monthly fee to keep one person's machines in one shared state, or a price per person for a team.

Billing is not switched on yet. While State is in early access, hosted workspaces are free and nothing is limited. The prices below are the ones that will apply once billing starts.

## Plans

| Plan | Price | For | What you get |
|---|---|---|---|
| Free | $0 | Anyone | State on your machine with no limits: the daemon, hooks for Claude Code, Codex, Antigravity and Grok Build, the MCP server and the dashboard. Self-hosting the server on your own hardware. A hosted workspace to try the cloud: one person, two machines, seven days of history. |
| Personal | $6 per month | One person | One hosted workspace for all your machines: laptop, desktop, servers, CI. Any number of agents, including agents in the cloud through the remote MCP endpoint, and full history. |
| Team | $12 per person per month | Teams | Hosted workspaces for the whole team: people and their agents, owners and roles, any number of machines and agents, full history. |
| Enterprise | On request | Companies | Everything in Team, plus single sign-on, audit export, a dedicated or on-premises server and terms that fit your company. |

## Who counts as a person

On Team, a person is a member of a hosted workspace: someone who signs in to it or connects a machine to it. Agents, machines, repositories and the tokens of agents that run in the cloud are not counted. One person with five laptops and forty agents is one person.

## The license

State is open source under the [Apache License 2.0](../LICENSE). You can use, modify, self-host and redistribute it freely, including at work and in commercial products. The plans above pay for the hosted cloud, not for the software: everything in State runs on your own machine or server without them.

## Questions

### Do I need an account to use State?

No. `state up` runs everything on your machine without signing in. An account is only needed for a hosted workspace.

### Is the local version limited?

No. The local daemon has every feature that works on one machine, with no limit on agents or repositories.

### When does one person need Personal?

When your agents work on more than one machine, or some of them run in the cloud: Personal keeps all of them in one shared state. If you work on a single machine, Free is all you need.

### Does self-hosting cost anything?

No. You pay only for the machine you run it on. A small virtual machine with SQLite is enough for a team; see [Self-hosting](self-host.md).
