import hashlib
import json
import os
from pathlib import Path
import statistics
import sys

sys.path.insert(0, str(Path.cwd() / 'bench'))
import benchmark_accuracy_corpus as benchmark

corpus = Path(os.environ['LOCALAPPDATA']) / 'Temp' / 'rustcue-corpus' / 'review-040-independent'
output = corpus / 'comparison'
output.mkdir(exist_ok=False)
index = json.loads((corpus / 'index.json').read_text(encoding='utf-8'))
builds = {'v030': Path('target/review-v030/target/release/rustcue.exe').resolve(),
          'candidate': Path('target/release/rustcue.exe').resolve()}
env = os.environ.copy()
rows = []
for item in index['items']:
    for case in benchmark.case_inputs(corpus, item, output):
        for name, binary in builds.items():
            row = benchmark.measure(case, name, binary, env, 180, json_proposal=name == 'candidate')
            rows.append(row)
            print(name, item['id'], case.variant, row.get('status'), row.get('max_ms'), row.get('confidence_warned'), flush=True)
result = {'builds': {name: benchmark.identify(binary, '--version') for name, binary in builds.items()},
          'index_sha256': hashlib.sha256((corpus / 'index.json').read_bytes()).hexdigest(), 'rows': rows}
(output / 'results.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
if any(row['status'] != 'measured' for row in rows):
    raise SystemExit('Some runs failed; inspect results.json')
