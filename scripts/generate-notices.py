"""Generate dependency attribution from installed npm packages and fetched Cargo sources."""
from pathlib import Path
import hashlib, json, os, subprocess

ROOT=Path(__file__).resolve().parent.parent

def license_files(directory):
    files=set()
    for p in directory.iterdir():
        name=p.name.lower()
        if p.is_file() and name.startswith(('license','licence','copying','notice','copyright')):
            files.add(p)
        elif p.is_dir() and name in ('licenses','licences'):
            files.update(f for f in p.rglob('*') if f.is_file())
    return sorted(files)

packages=[]
notice_sources=json.loads((ROOT/'third_party/license-sources.json').read_text())
lock=json.loads((ROOT/'package-lock.json').read_text())
for name,entry in lock['packages'].items():
    if not name or entry.get('dev'):continue
    directory=ROOT/name
    if not (directory/'package.json').exists():continue
    data=json.loads((directory/'package.json').read_text())
    files=license_files(directory)
    if data['name']=='pdfjs-dist':
        files=sorted(set(files)|{p for p in directory.rglob('*') if p.is_file() and p.name.lower().startswith(('license','notice','copying'))})
    packages.append(('npm',data['name'],data['version'],data.get('license',entry.get('license','See package source')),
                     'https://www.npmjs.com/package/'+data['name']+'/v/'+data['version'],directory,files))
metadata=json.loads(subprocess.check_output([os.environ.get('CARGO','cargo'),'metadata','--manifest-path',str(ROOT/'src-tauri/Cargo.toml'),'--locked','--offline','--format-version','1'],text=True))
for data in metadata['packages']:
    if data['name']=='lean-ide':continue
    directory=Path(data['manifest_path']).parent
    files=license_files(directory)
    if data.get('license_file'):
        f=directory/data['license_file']
        if f.is_file() and f not in files:files.append(f)
    if not files:
        files=[ROOT/entry['file'] for entry in notice_sources.get(data['name']+'@'+data['version'],[])]
    packages.append(('Cargo',data['name'],data['version'],data.get('license') or 'See package source',
                     'https://crates.io/crates/'+data['name']+'/'+data['version'],directory,files))
blocks={};entries=[];missing=[]
for ecosystem,name,version,license,source,directory,files in sorted(packages):
    references=[]
    for f in files:
        text='\n'.join(line.rstrip() for line in f.read_text(errors='replace').splitlines()).strip()
        if not text:continue
        key=hashlib.sha256(text.encode()).hexdigest()[:16]
        blocks.setdefault(key,text)
        label=str(f.relative_to(directory)) if f.is_relative_to(directory) else 'upstream/'+f.name
        references.append(label+' -> '+key)
    if not references:missing.append(f'{ecosystem}: {name} {version} ({license})')
    entries.append(f'{ecosystem}: {name} {version}\nDeclared license: {license}\nSource: {source}\nNotices: '+('; '.join(references) or 'No separate notice file in fetched package; consult source.')+'\n')
header='''TX third-party notices

TX source is MIT licensed. Dependencies retain their respective licenses.
This inventory is generated from locked npm packages and Cargo metadata. It
includes platform-specific and build dependencies, not just shipped runtime code.
License alternatives are recorded as declared upstream; the MIT/Apache options
are used where offered. Unmodified package source is available at the versioned
links below, including MPL-licensed files. Source and notices must be retained
as required by the respective upstream licenses when redistributing changes.

Identical license texts are deduplicated by the reference identifiers below.

'''
result=header+'\n'.join(entries)+'\n\nLICENSE AND NOTICE TEXTS\n'
for key,text in blocks.items():result+='\n'+'='*72+'\n'+key+'\n'+'='*72+'\n'+text+'\n'
(ROOT/'THIRD_PARTY_NOTICES.txt').write_text(result)
print(f'{len(packages)} package records, {len(blocks)} distinct notice texts, {len(result.encode())} bytes')
print('Packages without separate notice files:')
print('\n'.join(missing))
