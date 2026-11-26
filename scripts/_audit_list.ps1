param([string]$Root)
Get-ChildItem -Recurse -File $Root | Where-Object { $_.Extension -in '.rs','.toml','.h','.hpp' } | Sort-Object Length | ForEach-Object { '{0,8} {1}' -f $_.Length, $_.FullName }
