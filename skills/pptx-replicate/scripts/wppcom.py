# -*- coding: utf-8 -*-
"""共用：先按 PID 杀掉残留的 wpp.exe，再拿一个干净的 KWPP.Application。
（按名字杀进程会连宿主一起带走，所以只按 PID 杀。）"""
import subprocess, time


def kill_stale():
    out = subprocess.run(['tasklist', '/FI', 'IMAGENAME eq wpp.exe', '/FO', 'CSV', '/NH'],
                         capture_output=True).stdout.decode('gbk', 'ignore')
    pids = []
    for line in out.splitlines():
        parts = [p.strip('"') for p in line.split('","')]
        if len(parts) >= 2 and parts[0].lower().startswith('wpp'):
            pids.append(parts[1])
    for p in pids:
        subprocess.run(['taskkill', '/PID', p, '/F'], capture_output=True)
    if pids:
        time.sleep(1.0)
    return pids


def fresh():
    import win32com.client as win32
    kill_stale()
    app = win32.Dispatch('KWPP.Application')
    try:
        app.Visible = False
    except Exception:
        pass
    return app


def log_open(path):
    f = open(path, 'w', encoding='utf-8', buffering=1)

    def log(*a):
        s = ' '.join(str(x) for x in a)
        print(s)
        f.write(s + '\n')
    return log, f
