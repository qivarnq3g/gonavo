@echo off
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath '%~dp0gonavo.exe' -ArgumentList 'install' -WorkingDirectory '%~dp0' -Verb RunAs -Wait"
