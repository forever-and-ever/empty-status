# empty-status

```
                                 i3i3i3i                                        
                                 i3i3i3i3i3                                     
                                  i3i3i3i3i3i                                   
                                   i3i3i3i3i3                                   
                                    i3i3i3i3i3                                  
                                    i3i3i3i3i3                                  
                                     i3i3i3i3i                                  
                                      i3i3i3i3                                  
                                       i3i3i3i                                  
                                        i3i3i3                                  
                                         i3i3                i3i                
                                                          i3i3i3i3i             
               i3i                                 i3i3i3i3i3i3i3i3i            
              i3i3i                         i3i3i3i3i3i3i3i3i3i3i3i3i           
              i3i3i3                   i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i        
              i3i3i3             i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3       
              i3i3i3      i3i3i3i3i3i3i3i3i3i3i3i3i3i             i3i3i3i3i3i3  
             i3i3i3i3i3i3i3i3i3i3i3i3i3i                     i3i3i3i3i3i3i3i    
             i3i3i3i3i3i3i3i3i3i3                           i3i3i3i3i3i3i3i     
            i3i3i3i3i3i3i3i3                                i3i3i3i3i3i3i3i     
            i3i3i3  i3i                                    i3i3i3i3i3i3i3       
           i3i3i3i                                         i3i3i3i3i3i3i        
           i3i3i3i                                        i3i3i3i3i3i3          
          i3i3i3i3                                        i3i3i3i3i3i           
         i3i3i3i3           i3i3i           i3i            i3i3                 
         i3i3i3i3           i3i3i3i         i3i3i3i        i3                   
         i3i3i3i            i3i3i3i3         i3i3i3i3i                          
        i3i3i3i3            i3i3i3i3i         i3i3i3i3i3                        
        i3i3i3i             i3i3i3i3i          i3i3i3i3i3                       
        i3i3i3             i3i3i3i3i            i3i3i3i3i3                      
         i3i3i             i3i3i3i3              i3i3i3i3i3                     
         i3i3              i3i3i3i                i3i3i3i3i3                    
          i               i3i3i3i                  i3i3i3i3i                    
                         i3i3i3i                    i3i3i3i3                    
                         i3i3i3                       i3i3i3                    
                        i3i3i3                         i3i3i                    
                       i3i3i3                            i3i                    
                      i3i3i3                                                    
                     i3i3i3                                                     
                    i3i3i3                                                      
                   i3i3i3                                                       
                  i3i3i3                        i3i3i                           
                 i3i3i                     i3i3i3i3i3i3i                        
                i3i3i                 i3i3i3i3i3i3i3i3i3i                       
              i3i3i              i3i3i3i3i3i3i3i3i3i3i3i3                       
              i3i       i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3                        
                       i3i3i3i3i3i3i3i3i3i3i3i3i3i3                             
                         i3i3i3i3i3i3i3i3i                                      
                           i3i3i3i3  i3i3i                                      
                                     i3i3i3i                                    
                                     i3i3i3i                                    
                                      i3i3i3                                    
                                      i3i3i3                                    
                                      i3i3i3                                    
                                      i3i3i3                                    
                                      i3i3i3                                    
                                      i3i3i                                    
                                      i3i3i                                    
                                      i3i3i                                    
                                      i3i3i                                    
                                      i3i3i             i3i3i3i3i3i            
                                      i3i3i      i3i3i3i3i3i3i3i3i3i3          
                                      i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3        
                                i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i       
                       i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3       
              i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3      
        i3i3i3i3i3i3i3i3i3i3i3i3i3i3i3                         i3i3i3i3i3       
         i3i3i3i3i3i3i3i3i3i3i                                        i3        
          i3i3i3i3i3i3i3i                                                       
            i3i3i3i3i                                                           
              i3i                                                               
```

`empty-status` is a closed, interactive [i3bar](https://i3wm.org/docs/i3bar-protocol.html)
status line for Linux. One asynchronous reactor owns polling, clicks, rendering,
and persistence; malformed unit configuration becomes an inert red block rather
than killing its neighbors.

The built-in units cover battery, CPU, disks, memory, networking, time, weather,
Wi-Fi, and Claude/Codex/OpenRouter quota telemetry. There is deliberately no
plugin runtime.

## Install

Installation from crates.io requires Linux and Rust 1.98.0 or newer:

```sh
cargo install --locked empty-status
```

Then make it i3bar's status command:

```text
bar {
    status_command empty-status
}
```

The first run creates
`$XDG_CONFIG_HOME/empty-status/config.toml`, defaulting to
`~/.config/empty-status/config.toml`, with a working clock configuration.

## Configure

Units are declared from rightmost to leftmost. This is a complete minimal
configuration:

```toml
[global]
padding = 1

[[units]]
type = "Time"
poll_interval = 1.0
format = "%a %b %d %Y - %H:%M"
```

[`config.example.toml`](config.example.toml) is the complete annotated schema.
The root and every unit reject unknown keys. Expensive probes have enforced
cadence floors: 120 seconds for Weather and 10 seconds for Quota.

Available unit types:

| Type | Source |
|---|---|
| `Bat` | Linux power-supply sysfs |
| `Cpu` | CPU utilization |
| `Disk` | Linux block-device statistics |
| `Mem` | system memory utilization |
| `Net` | interface throughput and optional `ping` latency |
| `Quota` | Claude, Codex, and OpenRouter quota telemetry |
| `Time` | local time through a Chrono format string |
| `Weather` | Open-Meteo forecast and air-quality APIs |
| `Wifi` | Linux wireless netlink |

Codex quota requires Codex 1337's `codex quota` command. It shows a weekly
`[nickname 1w remaining%]` box for each saved account, without changing the active
login or any conversation's account. Set `account_nicknames` in the Quota unit to
an email-to-nickname map; unlisted accounts use their email. A failed account
shows `unavailable` without hiding the others.
Set `codex_binary` to an absolute path if the desktop PATH selects another build.

## Interact

Click memory to inspect the largest resident process. It returns to total
memory usage after 30 seconds, or immediately on another click. Restoring an
inspection after restart starts a fresh 30-second window.

Weather uses two independent mouse axes. Left click switches between immediate
and forecast values; right click cycles temperature, relative humidity, and
U.S. AQI. Humidity colors run from dry yellow through comfort and swamp greens,
then decay through bog brown into corpse purple. AQI keeps the EPA category
boundaries but uses the bar's continuous Base16 cold-to-hot scale, saturating
at violet for AQI 200.

Quota's left click switches between remaining quantities and reset windows.
Right click cycles configured providers, and middle click forces an immediate
refresh, subject to provider cooldowns. Claude and Codex report percentages; OpenRouter reports remaining U.S.
dollars.

Claude uses the account-usage endpoint behind Claude Code's `/usage`, not
session status-line telemetry. It rereads `$CLAUDE_CONFIG_DIR/.credentials.json`
(default `~/.claude/.credentials.json`) for each request. Sign in and renew
expired credentials through Claude Code; the bar never writes credentials or
rotates refresh tokens. No running conversation or helper is required.
This is an internal Anthropic endpoint, not a supported public API contract.

Healthy quota sources poll every minute by default. Each failed source retries
after 10 seconds, doubling on subsequent failures up to 10 minutes; success
resets the backoff. Unavailable accounts count as failure even if the CLI exits
successfully. HTTP `Retry-After` can extend the wait. Middle click does not
bypass provider deadlines. Failed requests retain the last successful sample
without refreshing its timestamp. These are metadata requests, not inference.

Remove `empty-status-claude-statusline` or `empty-status ingest-claude` calls
from Claude status-line scripts/settings. The helper and its Cargo feature have
been removed; the old `empty-status/claude-rate-limits.json` cache is ignored and
may be deleted.

The OpenRouter source reads a management key from the absolute `token_file`
named in configuration. The key is reread for every probe and is never emitted
to the status line or log.

## System Conduct

Local units default to one-second polling, except Net, Disk, and CPU load at
333 ms. CPU temperatures refresh no faster than once per second. CPU sensor
paths and disk selector resolutions are cached, rediscovered when reads fail,
and retried after disappearance. Memory rankings stream top-level procfs RSS
counters through one fixed buffer, without building a process/thread inventory;
only the winner's executable name is resolved.
Weather retains its 300-second default.

Equal local polling cadences share deadlines; delayed probes skip missed ticks.
One async scheduler drives the bar, with at most four blocking workers including
stdin. Memory totals read `/proc/meminfo` directly, and each network interface's
carrier and counters are acquired together without rebuilding their paths.

Interaction posture survives i3 and process restarts in
`$XDG_STATE_HOME/empty-status/posture.json`. The process writes one bounded,
per-session log to `$XDG_STATE_HOME/empty-status/last.log`; the file is
truncated on startup. Missing or corrupt posture never blocks startup.

Weather performs network requests to Open-Meteo. Air-quality values use the
CAMS ENSEMBLE forecast exposed by Open-Meteo and retain the EPA's U.S. AQI
category boundaries. Net can spawn `ping`; Quota can invoke `codex quota`,
read Claude's credentials and call Anthropic's account-usage endpoint, and call OpenRouter's authenticated
credits endpoint. No other unit performs external networking.

## Develop

[`SPEC.md`](SPEC.md) states the architecture and invariants. The canonical gate
formats, lints, tests, and builds documentation:

```sh
python3 scripts/check.py deep
```

Install the working tree into `~/.local/bin` after a completed change:

```sh
python3 scripts/install.py
```

## License

[MIT](LICENSE)
