---
before: block
commands: env $, printenv $, set $, export $, export -p $, declare -x $, get-childitem * env: $, get-childitem * env:/ $, gci * env: $, gci * env:/ $, dir * env: $, dir * env:/ $, ls * env: $, ls * env:/ $
---
# Keep secrets out of output

This would put every environment value, tokens included, into the chat. List the names only: `compgen -e`, or in PowerShell `[Environment]::GetEnvironmentVariables().Keys`. To see whether one is set: `[ -n "$NAME" ] && echo set`.
