@echo off
rem Fake kling CLI for the offline contract test. ASCII only on purpose:
rem cmd.exe parses .cmd files in the OEM codepage, so any UTF-8 Chinese here
rem would be garbled into garbage commands.
python "%~dp0fake.py" kling %*
