@echo off
title Connect Plink Debugger Pod
echo ========================================================
echo  Plink USB/IP Connection Utility (CMSIS-DAP + COM Port)
echo ========================================================

echo [*] Pinging Plink pod at 192.168.2.99...
ping -n 1 -w 1000 192.168.2.99 >nul 2>&1
if %ERRORLEVEL% NEQ 0 (
    echo [-] Error: Plink pod at 192.168.2.99 is not responding.
    echo     Please check board power and Ethernet cable.
    pause
    exit /b 1
)

echo [*] Checking and attaching Plink 3x CMSIS-DAP + Dual COM probes...
for %%B in (1-1 1-2 1-3) do (
    "C:\Program Files\USBip\usbip.exe" port | findstr /c:"usbip://192.168.2.99:3240/%%B" >nul 2>&1
    if errorlevel 1 (
        echo [*] Attaching busid %%B...
        "C:\Program Files\USBip\usbip.exe" attach --once -r 192.168.2.99 -b %%B
    ) else (
        echo [*] Busid %%B already attached. Skipping.
    )
)

"C:\Program Files\USBip\usbip.exe" port | findstr /c:"192.168.2.99" >nul 2>&1
if %ERRORLEVEL% EQU 0 (
    echo [+] SUCCESS: Plink 3x probes active on Windows!
    echo     1-1: SWD1 CMSIS-DAP v2 + UART0/UART1
    echo     1-2: SWD2 CMSIS-DAP v2
    echo     1-3: SWD3 CMSIS-DAP v2
    echo     Ready for Keil uVision, IAR EWARM, OpenOCD, and pyOCD.
) else (
    echo [-] Failed to attach device. Please verify board service status.
)

:done
ping 127.0.0.1 -n 3 >nul 2>&1
