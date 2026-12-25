# Makes a small NTFS drive (V:) in a virtual disk, with the kinds of files
# whose sizes are easy to get wrong. Used by the file table test in CI.
$ErrorActionPreference = 'Stop'
$disk = Join-Path $env:RUNNER_TEMP 'ntfs-test.vhdx'
@"
create vdisk file="$disk" maximum=1024 type=expandable
select vdisk file="$disk"
attach vdisk
create partition primary
format fs=ntfs quick label=ferrite
assign letter=V
"@ | Set-Content "$env:RUNNER_TEMP\disk.txt" -Encoding ascii
diskpart /s "$env:RUNNER_TEMP\disk.txt"
if (-not (Test-Path 'V:\')) { throw 'the test drive was not created' }

function New-Bytes($path, $size) { [IO.File]::WriteAllBytes($path, [byte[]]::new($size)) }

foreach ($d in 0..19) {
    New-Item -ItemType Directory "V:\folder $d\deeper\deepest" | Out-Null
    foreach ($f in 0..99) { New-Bytes "V:\folder $d\deeper\a rather long file name $f.dat" ($f * 137) }
}
# Moved after its parent's record, unusual names, empty.
Move-Item 'V:\folder 3\deeper' 'V:\folder 4\deeper\moved'
New-Bytes "V:\folder 1\$([char]0xE9)t$([char]0xE9) $([char]0x65E5)$([char]0x672C).txt" 321
New-Bytes 'V:\empty' 0
# One file at many places: too many names for one record.
New-Bytes 'V:\hardlink 0' 5000
foreach ($n in 1..60) {
    New-Item -ItemType HardLink "V:\folder 2\hardlink with a long name to fill its record $n" -Target 'V:\hardlink 0' | Out-Null
}
# Sparse: 200 MB long, nearly nothing stored.
New-Bytes 'V:\sparse' 10
fsutil sparse setflag V:\sparse
fsutil file seteof V:\sparse 209715200
# Compressed, and one with an alternate data stream.
New-Bytes 'V:\compressed' 3000000
compact /c V:\compressed | Out-Null
New-Bytes 'V:\streams' 77
Set-Content 'V:\streams' -Stream extra -Value ('x' * 10000)
# Deleted records stay in the table.
Remove-Item 'V:\folder 5\deeper' -Recurse
Write-VolumeCache V
