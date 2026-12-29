#!/usr/bin/env bash
# Offline only. No host discovery, credentials, profile, trust changes or publication.
# See crates/rb-hooks/tests/fixtures/{codex,opencode}/README.md for the export contract.
set -euo pipefail
umask 077
exec python3 -I - "$0" "$@" <<'PY'
import datetime
import json
import os
from pathlib import Path
import re
import sys
import tempfile

SCRIPT = Path(sys.argv[1]).resolve()
REPO = SCRIPT.parent.parent
AGENTS = ('codex', 'opencode')
CODEX = ('SessionStart', 'PostToolUse', 'Stop', 'PreCompact', 'UserPromptSubmit')
REDACTED = '<redacted>'
USAGE = '''Offline recorder (no live or trust mode):
  --stage EXPORT.json --agent codex|opencode --out-dir NEW_EXTERNAL_DIRECTORY
  --dry-run --agent codex|opencode|all [--out-dir DIRECTORY]
  --self-test'''


def require(condition):
    if not condition:
        raise ValueError('invalid export')


def unique_object(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs))
    return obj


def label(value):
    require(isinstance(value, str) and re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9._+-]{0,95}', value))
    require(not secret.search(value))
    return value


secret = re.compile(r'(?i)\bbearer\s+|sk-[a-z0-9]|AKIA[A-Z0-9]{12}|gh[pousr]_|-----BEGIN |'
                    r'(?:key|token|password|secret|credential)\s*[=:]|(?:users|home)[/\\]')
session_ids = {'session_id', 'sessionID', 'sessionId', 'thread_id', 'threadId', 'threadID'}
identifiers = session_ids | {'callback', 'marker', 'session', 'turn', 'turn_id', 'callID',
                             'tool_use_id', 'id', 'type', 'hook_event_name', 'tool', 'tool_name',
                             'source', 'version', 'permission_mode', 'status'}
private_fields = {'output', 'tool_response', 'message', 'reasoning', 'prompt', 'body', 'content',
                  'transcript', 'tool_input', 'text', 'command', 'patchText'}


def scrub(value, field='', private=False):
    # Preserve containers and field presence, not arbitrary string values.
    private = private or field in private_fields
    if isinstance(value, dict):
        clean = {}
        for key, child in value.items():
            require(re.fullmatch(r'[a-zA-Z0-9_.$:-]{1,128}', key) and not secret.search(key))
            clean[key] = scrub(child, key, private)
        return clean
    if isinstance(value, list):
        return [scrub(child, private=private) for child in value]
    if isinstance(value, str):
        if not private and field in identifiers:
            return label(value)
        if not private and field in ('cwd', 'directory') and value.startswith('/fixture/'):
            require(all(re.fullmatch(r'[a-zA-Z0-9_-][a-zA-Z0-9_.-]*', part) and not secret.search(part)
                        for part in value.split('/')[2:]))
            return value
        return REDACTED
    return value


def check_result(value, sessions):
    if isinstance(value, dict):
        require(not value.get('error') and value.get('status') not in ('error', 'failed'))
        require(value.get('success', True) is True)
        for field, child in value.items():
            if field in ('exit_code', 'exitCode', 'exit'):
                require(type(child) is int and child == 0)
            elif field in ('is_error', 'isError'):
                require(child is False)
            elif field in session_ids:
                sessions.add(label(child))
            else:
                check_result(child, sessions)
    elif isinstance(value, list):
        for child in value:
            check_result(child, sessions)


def projection(agent, row):
    require(set(row) == {'callback', 'args'} and isinstance(row['args'], list))
    args = row['args']
    require(all(isinstance(arg, dict) for arg in args))
    if agent == 'codex':
        require(row['callback'] == 'stdin' and len(args) == 1)
        obj = args[0]
        require(obj.get('hook_event_name') in CODEX)
        label(obj['session_id'])
        if obj['hook_event_name'] == 'PostToolUse':
            label(obj['tool_name'])
            require('tool_input' in obj and 'tool_response' in obj)
        return obj
    if row['callback'] == 'event':
        require(len(args) == 1)
        event = args[0]['event']
        kind = label(event['type'])
        require(kind in ('session.created', 'session.idle', 'session.compacted', 'session.deleted'))
        props = event['properties']
        info = props.get('info', {})
        require(isinstance(props, dict) and isinstance(info, dict))
        result = {'type': kind, 'properties': props}
        for field, nested in [('sessionID', 'id'), ('directory', 'directory')]:
            if field in props or nested in info:
                require(field not in props or nested not in info or props[field] == info[nested])
                result[field] = props.get(field, info.get(nested))
        label(result['sessionID'])
        return result
    require(row['callback'] == 'tool.execute.after' and len(args) == 2)
    inputs, outputs = args
    label(inputs['sessionID'])
    label(inputs['tool'])
    require('args' in inputs and 'output' in outputs)
    return {'type': row['callback'],
            **{key: inputs[key] for key in ('tool', 'sessionID', 'callID', 'args', 'directory') if key in inputs},
            **{key: outputs[key] for key in ('output', 'title', 'metadata') if key in outputs}}


def read_export(path, agent):
    require(path.is_file() and not path.is_symlink())
    limit = 8 * 1024 * 1024
    with path.open('rb') as source:
        data = source.read(limit + 1)
    require(0 < len(data) <= limit)
    meta = json.loads(data.decode('utf-8'), object_pairs_hook=unique_object)
    rows = meta.pop('records')
    require(isinstance(rows, list) and 0 < len(rows) <= 10000)
    flags = ('authorized', 'isolated', 'sanitized', 'reviewed')
    labels = ('mode', 'platform', 'configuration', 'consumer', 'reproduction')
    require(set(meta) == {'fixture_version', 'agent', 'host_version', 'date', 'source', 'producer_exit', 'missing', *flags, *labels})
    require(type(meta['fixture_version']) is int and meta['fixture_version'] == 1)
    require(meta['agent'] == agent and meta['source'] in ('synthetic', 'native'))
    require(type(meta['producer_exit']) is int and meta['producer_exit'] == 0)
    require(all(meta[key] is True for key in flags))
    require(re.fullmatch(r'\d+\.\d+\.\d+(?:[-+][\w.-]+)?', label(meta['host_version'])))
    require(datetime.date.fromisoformat(meta['date']).isoformat() == meta['date'])
    require(isinstance(meta['missing'], list))
    for value in [*(meta[key] for key in labels), *meta['missing']]:
        label(value)

    timeline = []
    projections = []
    fired = 0
    turns = set()
    sessions = set()
    for row in rows:
        require(isinstance(row, dict))
        if 'marker' in row:
            sessions.add(label(row['session']))
            if row['marker'] == 'user_turn':
                require(set(row) == {'marker', 'session', 'turn'})
                turn = label(row['turn'])
                require(turn not in turns)
                turns.add(turn)
            else:
                require(set(row) == {'marker', 'session'})
                require(row['marker'] in ('start', 'resume', 'cancel', 'exit', 'compaction'))
        elif set(row) == {'result'}:
            result = row['result']
            # Result output is not a callback, a turn marker or a success signal.
            require(isinstance(result, dict) and result.get('type') in (
                'step_start', 'step_finish', 'tool_use', 'text', 'thread.started',
                'turn.started', 'turn.completed', 'item.started', 'item.updated', 'item.completed'))
            check_result(result, sessions)
        else:
            projected = projection(agent, row)
            sessions.add(projected['session_id' if agent == 'codex' else 'sessionID'])
            fired += (projected.get('hook_event_name') == 'Stop' if agent == 'codex'
                      else projected['type'] == 'session.idle')
            projections.append(scrub(projected))
        timeline.append(scrub(row))
    require(projections and len(sessions) == 1)
    return {'timeline.jsonl': timeline, 'projections.jsonl': projections,
            'terminus.json': [{'verdict': 'ambiguous', 'fired': fired or None, 'turns': len(turns) or None}],
            'manifest.json': [meta]}


def external(out):
    # Resolve ancestors, including aliases of the fixture tree. Never follow a
    # final symlink (including a dangling one) or reuse a prior version.
    require(not out.is_symlink())
    out = out.resolve()
    require(out != REPO and REPO not in out.parents)
    return out


def stage(source, agent, out):
    out = external(out)
    files = read_export(source, agent)
    # Serialize the whole set before reserving the new directory. A write error
    # cannot leave a valid manifest: it is written last and never overwritten.
    encoded = {name: ''.join(json.dumps(row, allow_nan=False) + '\n' for row in rows)
               for name, rows in files.items()}
    out.mkdir(mode=0o700)
    for name, content in encoded.items():
        with (out / name).open('x') as file:
            file.write(content)
    print('Staged for review only; cadence and native support remain unqualified.')


def dry_run(agent, out):
    out = external(out)
    out.mkdir(parents=True, exist_ok=True)
    agents = AGENTS if agent == 'all' else (agent,)
    require(all(not os.path.lexists(out / name) for name in agents))
    for name in agents:
        root = out / name
        root.mkdir()
        if name == 'codex':
            (root / '.codex').mkdir()
            # Validate stdin only. This layout must not collect raw payloads.
            hooks = {}
            for event in CODEX[:4]:
                group = {'hooks': [{'type': 'command', 'command': "python3 -I -c 'import json,sys; json.load(sys.stdin)'"}]}
                if event == 'PostToolUse':
                    group['matcher'] = '*'
                hooks[event] = [group]
            (root / '.codex/hooks.json').write_text(json.dumps({'hooks': hooks}, indent=2))
        else:
            plugin = root / '.opencode/plugin/fixture-logger.mjs'
            plugin.parent.mkdir(parents=True)
            plugin.write_bytes((SCRIPT.parent / 'fixtures/opencode-logger/plugin.js').read_bytes())
        (root / 'terminus.json').write_text(json.dumps({'verdict': 'ambiguous', 'fired': None, 'turns': None}))
        (root / 'README.md').write_text(f'# {name} Fixture Status\n\n## Provenance\n\nOffline dry run only.\n\n## Files\n\nNo recordings.\n')


def main(args):
    if args in (['-h'], ['--help']):
        print(USAGE)
        return
    if args == ['--self-test']:
        sample = {'cwd': '/Users/fictional/work', 'output': 'body', 'metadata': {'exit': 0, 'token': 'private'}}
        clean = scrub(sample)
        require(clean == {'cwd': REDACTED, 'output': REDACTED, 'metadata': {'exit': 0, 'token': REDACTED}})
        require(scrub(clean) == clean)
        with tempfile.TemporaryDirectory() as temp:
            dry_run('all', Path(temp))
        print('self-test PASS')
        return
    dry = '--dry-run' in args
    if dry:
        args.remove('--dry-run')
    opts = dict(zip(args[::2], args[1::2]))
    if len(args) != len(opts) * 2 or not all(opts.values()):
        sys.exit(USAGE)
    agent = opts.get('--agent')
    if dry and set(opts) <= {'--agent', '--out-dir'} and agent in (*AGENTS, 'all'):
        if '--out-dir' in opts:
            dry_run(agent, Path(opts['--out-dir']))
        else:
            with tempfile.TemporaryDirectory() as temp:
                dry_run(agent, Path(temp))
        print('Dry run only; no recording.')
    elif not dry and set(opts) == {'--agent', '--stage', '--out-dir'} and agent in AGENTS:
        stage(Path(opts['--stage']), agent, Path(opts['--out-dir']))
    else:
        sys.exit(USAGE)


try:
    main(sys.argv[2:])
except (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError, RuntimeError):
    sys.exit('Recorder refused input or destination. Check reviewed export and use a fresh external directory.')
PY
