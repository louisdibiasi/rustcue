import argparse, math, random, wave, struct, subprocess, time, tempfile, pathlib, os, json, statistics, shutil
root=pathlib.Path.cwd()
parser=argparse.ArgumentParser(description='Measure embedded and audio references on synthetic speech-like waveforms.')
parser.add_argument('--minutes', type=int, default=5)
parser.add_argument('--before', type=pathlib.Path, help='Optional baseline executable to measure on identical media')
args=parser.parse_args()
if args.minutes < 1: parser.error('--minutes must be positive')
exe=root/'target/release'/('rustcue.exe' if os.name == 'nt' else 'rustcue')
random.seed(23)
with tempfile.TemporaryDirectory() as d:
 p=pathlib.Path(d); duration=args.minutes*60; starts=[]; t=3.
 while t < duration-4:
  length=random.uniform(1.0,2.4); starts.append((t,t+length)); t+=length+random.uniform(.8,2.5)
 def stamp(ms):
  ms=int(round(ms)); return f'{ms//3600000:02}:{ms//60000%60:02}:{ms//1000%60:02},{ms%1000:03}'
 def sub(shift):
  return ''.join(f'{i+1}\n{stamp((a+shift)*1000)} --> {stamp((b+shift)*1000)}\nDialogue\n\n' for i,(a,b) in enumerate(starts))
 (p/'ref.srt').write_text(sub(0),encoding='utf8'); (p/'input.srt').write_text(sub(2),encoding='utf8')
 with wave.open(str(p/'audio.wav'),'wb') as w:
  w.setparams((1,2,8000,duration*8000,'NONE','not compressed'))
  index=0
  for second in range(duration):
   data=[]
   for n in range(8000):
    s=second+n/8000
    while index<len(starts) and s>starts[index][1]: index+=1
    active=index<len(starts) and starts[index][0]<=s<=starts[index][1]
    voice=math.sin(2*math.pi*130*s)+.4*math.sin(2*math.pi*260*s)+.2*math.sin(2*math.pi*390*s)
    loud=.6+.4*math.sin(2*math.pi*4*s)
    data.append(int(voice*loud*9000) if active else 0)
   w.writeframes(struct.pack('<8000h',*data))
 subprocess.run([os.environ.get('RUSTCUE_FFMPEG_PATH', shutil.which('ffmpeg') or 'ffmpeg'),'-v','error','-y','-i',str(p/'audio.wav'),'-i',str(p/'ref.srt'),'-map','0:a','-map','1:s','-c:a','pcm_s16le','-c:s','srt',str(p/'movie.mkv')],check=True)
 for label,binary in ([('before',args.before)] if args.before else []) + [('current',exe)]:
  for mode in ('embedded','audio'):
   times=[]; offsets=[]; refs=[]
   for i in range(3):
    command=[str(binary),str(p/'movie.mkv'),str(p/'input.srt'),str(p/'out.srt'),'--json','--dry-run','--no-split','-g']
    if mode=='audio':command.append('--force-audio')
    before=time.perf_counter(); result=subprocess.run(command,capture_output=True,text=True); times.append(time.perf_counter()-before)
    obj=json.loads(result.stdout); offsets.append(sorted(set(obj.get('offsets_ms', [])))); refs.append(obj.get('reference'))
    if result.returncode not in (0,3): print(result.stderr); raise SystemExit(result.returncode)
   print(label,mode, 'median_sec',round(statistics.median(times),3),'runs', [round(x,3) for x in times], 'offsets_ms',offsets,'references',refs, 'expected_ms',-2000, 'cues',len(starts),flush=True)
