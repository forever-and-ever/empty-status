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
Wi-Fi, and Anthropic/OpenAI/OpenRouter quota telemetry. There is deliberately no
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
| `Quota` | Anthropic, OpenAI, and OpenRouter quota telemetry |
| `Time` | local time through a Chrono format string |
| `Weather` | Open-Meteo forecast and air-quality APIs |
| `Wifi` | Linux wireless netlink |

Declare each quota provider as a table under its Quota unit:
`[units.anthropic]`, `[units.openai]`, or `[units.openrouter]`. Right click
cycles the declared providers in that order; undeclared providers are never
read. Subscription quota requires Codex 1337's shared app-server and its
`codex quota --provider anthropic|openai` interface. Anthropic shows 5-hour and
weekly quota for each account, less any window its plan lacks; OpenAI shows
weekly quota. A subscription's `accounts` lists the accounts to show, in order,
by Codex nickname, email, or account ID, and unlisted accounts are never read;
without it, every saved account appears. Boxes carry Codex's nickname, falling
back to email and then account ID, so name accounts in Codex. Reads never
change the active login or a conversation's account. Set `codex_binary` to an
absolute path if the desktop PATH selects another build.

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
Right click cycles declared providers, and middle click forces an immediate
refresh, subject to provider cooldowns. Anthropic and OpenAI report
percentages; OpenRouter reports remaining U.S. dollars.

Sign in through Codex. Its shared app-server owns the credential store, renewal,
quota cache, per-account cooldowns, and account nicknames for both subscription
providers. The bar does not read Claude Code credentials or call Anthropic
directly. Cached quota retains its acquisition time. An account refresh failure
keeps its last values with a degraded border. Accounts without known data, and
listed accounts Codex cannot resolve, show `unavailable` without hiding their
peers; when no listed account can be read, the provider keeps its last sample.

Healthy quota sources poll every minute by default. Subscription responses
carry the next permitted refresh time for each account, including the shared
cache's healthy 60-second lifetime. The bar schedules the earliest account
deadline; accounts still cooling down remain cached. CLI failures and OpenRouter
failures retry after 10 seconds, doubling up to 10 minutes; success resets the
backoff. HTTP `Retry-After` can extend the wait. Middle click does not bypass
deadlines. Failed requests retain the last successful sample without refreshing
its timestamp. These are metadata requests, not inference.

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
category boundaries. Net can spawn `ping`; Quota invokes Codex's shared quota
interface and calls OpenRouter's authenticated credits endpoint. No other unit
performs external networking.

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
