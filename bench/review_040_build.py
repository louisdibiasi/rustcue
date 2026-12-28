import hashlib
import json
import os
from pathlib import Path
import sys
import urllib.request

sys.path.insert(0, str(Path.cwd() / 'bench'))
import build_accuracy_corpus as builder

root = Path(os.environ['LOCALAPPDATA']) / 'Temp' / 'rustcue-corpus' / 'review-040-independent'
root.mkdir(exist_ok=False)
specs = [
    ('de-gesine', 'de', 'Gesine', 'ueber_die_weiber_librivox', 'weiber_a_schopenhauer_64kb.mp3', 5342690, '4dfc7d38df2513560bec0394debb87265fbe7a2f'),
    ('en-decker', 'en', 'Aaron Decker', 'christiancommonwealth_2106_librivox', 'christiancommonwealth_0_eliot_64kb.mp3', 14141137, '063f37a3577f8e321a4c4def67b3a4c6301b00fc'),
]
items = []
for name, lang, reader, archive, filename, size, digest in specs:
    url = f'https://archive.org/download/{archive}/{filename}'
    source = root / filename
    with urllib.request.urlopen(url, timeout=120) as remote, source.open('wb') as dest:
        while chunk := remote.read(1024 * 1024):
            dest.write(chunk)
    data = source.read_bytes()
    if len(data) != size or hashlib.sha1(data).hexdigest() != digest:
        raise ValueError(f'checksum or size mismatch: {filename}')
    item = {'id': name, 'language': lang, 'reader': reader, 'split': 'held-out', 'seconds': 240,
            'source_url': url, 'source_bytes': size, 'source_sha256': hashlib.sha256(data).hexdigest(),
            'license': 'public domain (LibriVox recording)'}
    items.append(builder.build_item(item, [source], root))
builder.write_json(root / 'index.json', {'schema': 1, 'items': items})
print(root)
