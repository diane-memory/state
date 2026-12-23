# The lab: teams of agents against State

Scripts that run several agents of different kinds against a State of their own, with and without
State where the outcome can be scored, to find where State fails, misleads or adds nothing.

- `labkit.py`: the parts. A daemon in its own folder and on its own port; `Claude` (headless Claude
  Code on `ANTHROPIC_API_KEY`), `Gemini` (an agent loop over the Gemini API with State's MCP tools,
  its shell sandboxed with `bwrap`), `Session` (any script as an agent: State's real hook binary and
  MCP server around each step); what State told whom; transcripts.
- `s`: the same `Session` as a command, to play an agent by hand or give one to a subagent.
- `withkeys`: runs a script with the two model keys, and only them, from Doppler.
- `cases/`: the scenarios. Each prints one JSON scorecard.
- `JOURNAL.md`: what each run asked, got and changed, in a few lines.

Money: every paid agent reserves its worst case in a ledger (`STATE_LAB_LEDGER`) before it starts;
a run that would pass the ledger's cap does not start.

```bash
cargo build --release
export STATE_LAB_LEDGER=/tmp/lab/ledger.json STATE_LAB_DOPPLER="-p PROJECT -c CONFIG"
python3 -c "import sys; sys.path.insert(0, 'tools/lab'); from labkit import Ledger; Ledger().cap('anthropic', 2)"
tools/lab/withkeys python3 tools/lab/cases/whose_calls.py --out /tmp/lab/whose
```

`STATE_LAB_BIN` names the folder of another build, to compare two.
