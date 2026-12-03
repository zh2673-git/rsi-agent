@echo off
rem Fake jimeng CLI for the offline contract test. ASCII only (see kling.cmd).
python "%~dp0fake.py" jimeng %*
