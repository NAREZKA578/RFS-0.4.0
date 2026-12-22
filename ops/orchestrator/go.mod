module rfs-orchestrator

go 1.22

// GO-2026-7038: encoding/json in 1.27.3 can be made to consume excessive
// memory by unused JSON errors. Fixed in 1.27.5; GOTOOLCHAIN=auto honours
// this line in every build, CI included.
toolchain go1.27.5

require (
	github.com/gdamore/tcell/v2 v2.8.1
	github.com/rivo/tview v0.42.0
	golang.org/x/sys v0.29.0
)

require (
	github.com/gdamore/encoding v1.0.1 // indirect
	github.com/lucasb-eyer/go-colorful v1.2.0 // indirect
	github.com/mattn/go-runewidth v0.0.16 // indirect
	github.com/rivo/uniseg v0.4.7 // indirect
	golang.org/x/term v0.28.0 // indirect
	golang.org/x/text v0.21.0 // indirect
)
