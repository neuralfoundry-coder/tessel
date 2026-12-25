# Redistributable ConPTY

The console host that Windows Terminal ships, x64 only. It passes output through about
five times faster than the one built into Windows 11 26100 (measured with
`crates/host/examples/throughput.rs`).

Copy `conpty.dll` and `OpenConsole.exe` next to `tessel-host.exe`. The host loads them by
absolute path from there, and uses the console built into Windows if either is missing.

- Package: Microsoft.Windows.Console.ConPTY 1.25.261218001, MIT license (as declared in
  the package; the license text is in `LICENSE`)
- Source: https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/1.25.261218001/microsoft.windows.console.conpty.1.25.261218001.nupkg
- Project: https://github.com/microsoft/terminal
- Both files carry a valid Authenticode signature of Microsoft Corporation.

SHA-256:

| File | From | Hash |
| --- | --- | --- |
| package | | `86E2D70F26646B6D717471D31D3C66651DE9C2D96FD3E893A798E1682C9054ED` |
| `conpty.dll` | `runtimes/win-x64/native/` | `0942FB3251D93A0DA10FDB14A67ADDD841ED884FA2E3198EDEBCF11A226D6A12` |
| `OpenConsole.exe` | `build/native/runtimes/x64/` | `DF8593637A0609B291633C5652BDF887B3D7375C2E68194F56A6593525744980` |
