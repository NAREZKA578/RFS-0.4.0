# Registry format checker for .DOC/BUGS.md.
#
# ASCII-only on purpose: PowerShell 5.1 reads a BOM-less .ps1 as ANSI, so any
# Cyrillic written literally here would corrupt the patterns (the repo has
# already paid for that lesson). Cyrillic is matched through \u escapes and
# built from char codes.
#
# It checks the invariants the registry's own rules state:
#   * one status field per numbered entry, and only the two allowed words;
#   * no duplicate Баг№ headers;
#   * a "Сделано" entry carries an "Исправлен как" block;
#   * the required fields (file, type, description label) are present.
#
# Exit code 1 when any violation is found, 0 otherwise.

param([string]$Path = ".DOC\BUGS.md")

$ErrorActionPreference = "Stop"
$text = [IO.File]::ReadAllText((Resolve-Path $Path), [Text.Encoding]::UTF8)

$header = '\u0411\u0430\u0433\u2116(\d+)'
$statusLabel = '\u0421\u0442\u0430\u0442\u0443\u0441:'
$fixLabel = '\u0418\u0441\u043f\u0440\u0430\u0432\u043b\u0435\u043d \u043a\u0430\u043a:'
$fileLabel = '\u0411\u0430\u0433 \u0432 \u0444\u0430\u0439\u043b\u0435:'
$typeLabel = '\u0422\u0438\u043f \u0431\u0430\u0433\u0430:'
$descLabel = '\u0447\u0451\u043c \u0437\u0430\u043a\u043b\u044e\u0447\u0430\u0435\u0442\u0441\u044f'

$done = -join ([char[]]@(0x421, 0x434, 0x435, 0x43b, 0x430, 0x43d, 0x43e))
$notDone = (-join ([char[]]@(0x41d, 0x435))) + ' ' + $done

$headers = [regex]::Matches($text, "(?m)^$header")
$numbers = @()
$problems = @()

for ($i = 0; $i -lt $headers.Count; $i++) {
    $start = $headers[$i].Index
    $end = if ($i + 1 -lt $headers.Count) { $headers[$i + 1].Index } else { $text.Length }
    $body = $text.Substring($start, $end - $start)
    $number = [int]$headers[$i].Groups[1].Value
    $numbers += $number

    # Matches, not Match: an entry with two "Статус:" lines used to pass on its
    # first one and the second was never looked at.
    $statusMatches = [regex]::Matches($body, "$statusLabel\s*([^\r\n]+)")
    $status = ""
    if ($statusMatches.Count -eq 0) {
        $problems += "B#$number has no status"
    } else {
        if ($statusMatches.Count -gt 1) {
            $problems += "B#$number has $($statusMatches.Count) status fields (exactly one required)"
        }
        foreach ($match in $statusMatches) {
            $value = $match.Groups[1].Value.Trim()
            if ($value -ne $done -and $value -ne $notDone) {
                $problems += "B#$number has a non-standard status [$value]"
            }
        }
        $status = $statusMatches[0].Groups[1].Value.Trim()
    }
    if ($status -eq $done -and $body -notmatch $fixLabel) {
        $problems += "B#$number is marked done without an 'fix' block"
    }
    if ($body -notmatch $fileLabel) { $problems += "B#$number has no file field" }
    if ($body -notmatch $typeLabel) { $problems += "B#$number has no type field" }
    if ($body -notmatch $descLabel) { $problems += "B#$number has no description field" }
}

$duplicates = $numbers | Group-Object | Where-Object Count -gt 1

"entries: {0}" -f $numbers.Count
"unique numbers: {0}" -f (($numbers | Sort-Object -Unique).Count)
"max number: {0}" -f (($numbers | Measure-Object -Maximum).Maximum)
"duplicate headers: {0}" -f (($duplicates | ForEach-Object { "$($_.Name)x$($_.Count)" }) -join ', ')
"violations: {0}" -f $problems.Count
$problems | Select-Object -First 50 | ForEach-Object { "  $_" }

if ($problems.Count -gt 0 -or $duplicates) { exit 1 }
exit 0
