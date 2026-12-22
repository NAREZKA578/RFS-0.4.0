package supervisor

import (
	"bytes"
	"strings"
	"testing"
	"time"

	"github.com/gdamore/tcell/v2"
	"github.com/rivo/tview"
)

func TestPrintProfiles(t *testing.T) {
	var buf bytes.Buffer
	PrintProfiles(&buf, []ProfileRow{
		{Name: "main", State: "running", PID: 1234, Addr: "127.0.0.1:7777", Uptime: "1h2m", MemMB: 256.5, CPU: 12.3, Tags: []string{"prod"}},
		{Name: "beta", State: "stopped", PID: 0, Addr: "-", Uptime: "-", MemMB: 0, CPU: 0, Tags: []string{"dev"}},
		{Name: "gamma", State: "error", PID: 5678, Addr: "127.0.0.1:7779", Uptime: "0s", MemMB: 0, CPU: 0, Tags: []string{}},
	})
	out := buf.String()
	if !strings.Contains(out, "main") {
		t.Error("output should contain profile name 'main'")
	}
	if !strings.Contains(out, "running") {
		t.Error("output should contain state 'running'")
	}
	if !strings.Contains(out, "1234") {
		t.Error("output should contain PID")
	}
	if !strings.Contains(out, "prod") {
		t.Error("output should contain tag 'prod'")
	}
	if !strings.Contains(out, "error") {
		t.Error("output should contain state 'error'")
	}
}

func TestPrintStatus(t *testing.T) {
	var buf bytes.Buffer
	PrintStatus(&buf, "main", "running", 42, "127.0.0.1:7777", "1h2m", 256.5, 12.3)
	out := buf.String()
	if !strings.Contains(out, "profile: main") {
		t.Error("output should contain profile name")
	}
	if !strings.Contains(out, "running") {
		t.Error("output should contain state")
	}
	if !strings.Contains(out, "256.5") {
		t.Error("output should contain memory")
	}
}

func TestPrintUsage(t *testing.T) {
	var buf bytes.Buffer
	PrintUsage(&buf)
	out := buf.String()
	if !strings.Contains(out, "start") {
		t.Error("usage should mention start")
	}
	if !strings.Contains(out, "--server") {
		t.Error("usage should mention --server")
	}
	if !strings.Contains(out, "--auto-restart") {
		t.Error("usage should mention --auto-restart")
	}
	if !strings.Contains(out, "--ui") {
		t.Error("usage should mention --ui")
	}
	if !strings.Contains(out, "say-all") {
		t.Error("usage should mention say-all")
	}
	if !strings.Contains(out, "profile-create") {
		t.Error("usage should mention profile-create")
	}
	if !strings.Contains(out, "config-set") {
		t.Error("usage should mention config-set")
	}
}

func TestBox(t *testing.T) {
	var buf bytes.Buffer
	Box(&buf, "Title", []string{"line one", "line two"})
	out := buf.String()
	if !strings.Contains(out, "Title") {
		t.Error("box should contain title")
	}
	if !strings.Contains(out, "line one") {
		t.Error("box should contain first line")
	}
	if !strings.Contains(out, "line two") {
		t.Error("box should contain second line")
	}
	// Every row of the box must have the same visible width: the body used
	// to be one column wider than the top and bottom borders.
	want := -1
	for _, line := range strings.Split(strings.TrimRight(out, "\n"), "\n") {
		got := len([]rune(line))
		if want < 0 {
			want = got
			continue
		}
		if got != want {
			t.Errorf("box line %q is %d columns wide, want %d", line, got, want)
		}
	}

	// A title longer than every line is the case that used to widen the top
	// border by one: the loop above only proves anything when a body line is
	// the longest.
	buf.Reset()
	Box(&buf, "A VERY LONG TITLE", []string{"x"})
	want = -1
	for _, line := range strings.Split(strings.TrimRight(buf.String(), "\n"), "\n") {
		got := len([]rune(line))
		if want < 0 {
			want = got
			continue
		}
		if got != want {
			t.Errorf("title-wide box line %q is %d columns, want %d", line, got, want)
		}
	}
}

func TestPrintHealth(t *testing.T) {
	var buf bytes.Buffer
	PrintHealth(&buf, "main", true, "127.0.0.1:7778")
	out := buf.String()
	if !strings.Contains(out, "healthy") {
		t.Error("healthy output should contain 'healthy'")
	}

	buf.Reset()
	PrintHealth(&buf, "main", false, "127.0.0.1:7778")
	out = buf.String()
	if !strings.Contains(out, "UNHEALTHY") {
		t.Error("unhealthy output should contain 'UNHEALTHY'")
	}
}

func TestPrintMetrics(t *testing.T) {
	var buf bytes.Buffer
	PrintMetrics(&buf, "main", "running", 42, "1h2m", 256.5, 12.3, 2, 0, true)
	out := buf.String()
	if !strings.Contains(out, "256.5") {
		t.Error("metrics should contain memory")
	}
	if !strings.Contains(out, "restarts:") {
		t.Error("metrics should contain restart count")
	}
	if !strings.Contains(out, "ok=true") {
		t.Error("metrics should contain health ok")
	}
}

func TestPrintTable(t *testing.T) {
	tableData := [][]string{
		{"main", "running", "1234"},
		{"beta", "stopped", "0"},
	}
	var buf bytes.Buffer
	PrintTable(&buf,
		[]string{"NAME", "STATE", "PID"},
		tableData,
		func(row, col int) string {
			if col == 1 && tableData[row][col] == "running" {
				return "\033[32m" // green
			}
			return ""
		},
	)
	out := buf.String()
	if !strings.Contains(out, "NAME") {
		t.Error("table should contain header")
	}
	if !strings.Contains(out, "main") {
		t.Error("table should contain row data")
	}
	if !strings.Contains(out, "beta") {
		t.Error("table should contain second row")
	}
}

func TestHeader(t *testing.T) {
	var buf bytes.Buffer
	Header(&buf, "Section Title")
	out := buf.String()
	if !strings.Contains(out, "Section Title") {
		t.Error("header should contain title")
	}
	if !strings.Contains(out, "─────────────") {
		t.Error("header should contain underline")
	}
}

func TestSeparator(t *testing.T) {
	var buf bytes.Buffer
	Separator(&buf)
	out := buf.String()
	expected := strings.Repeat("─", 60)
	if !strings.Contains(out, expected) {
		t.Error("separator should contain 60 dashes")
	}
}

func TestPrintJSON(t *testing.T) {
	var buf bytes.Buffer
	PrintJSON(&buf, `{"name":"main","port":7778}`)
	out := buf.String()
	if !strings.Contains(out, "name") {
		t.Error("json output should contain key")
	}
	if !strings.Contains(out, "main") {
		t.Error("json output should contain value")
	}
	if !strings.Contains(out, "port") {
		t.Error("json output should contain port key")
	}
	if !strings.Contains(out, "7778") {
		t.Error("json output should contain port value")
	}
}

func TestProgressBar(t *testing.T) {
	var buf bytes.Buffer
	ProgressBar(&buf, "memory", 256.5, 1024.0, 40)
	out := buf.String()
	if !strings.Contains(out, "memory") {
		t.Error("progress bar should contain label")
	}
	if !strings.Contains(out, "█") {
		t.Error("progress bar should contain filled blocks")
	}
	if !strings.Contains(out, "░") {
		t.Error("progress bar should contain empty blocks")
	}
}

func TestProgressBarFull(t *testing.T) {
	var buf bytes.Buffer
	ProgressBar(&buf, "cpu", 100.0, 100.0, 20)
	out := buf.String()
	if !strings.Contains(out, "100.0%") {
		t.Error("progress bar should show 100% when full")
	}
}

func TestPanel(t *testing.T) {
	var buf bytes.Buffer
	Panel(&buf, "Test Panel", []string{"line one", "line two"}, ColorBold)
	out := buf.String()
	if !strings.Contains(out, "Test Panel") {
		t.Error("panel should contain title")
	}
	if !strings.Contains(out, "line one") {
		t.Error("panel should contain content line one")
	}
	if !strings.Contains(out, "line two") {
		t.Error("panel should contain content line two")
	}
}

func TestStripANSI(t *testing.T) {
	// stripANSI is unexported, test via colorize output
	colored := colorize("hello", ColorRed)
	plain := stripANSI(colored)
	if plain != "hello" {
		t.Errorf("stripANSI should remove color codes, got %q", plain)
	}
}

func TestDashboard(t *testing.T) {
	var buf bytes.Buffer
	rows := []ProfileRow{
		{Name: "main", State: "running", PID: 1234, Addr: "127.0.0.1:7777", Uptime: "1h2m", MemMB: 256.5, CPU: 12.3, Tags: []string{"prod"}},
		{Name: "beta", State: "stopped", PID: 0, Addr: "-", Uptime: "-", MemMB: 0, CPU: 0, Tags: []string{"dev"}},
	}
	Dashboard(&buf, rows, 256.5, 12.3)
	out := buf.String()
	if !strings.Contains(out, "RFS Server Supervisor") {
		t.Error("dashboard should contain title")
	}
	if !strings.Contains(out, "main") {
		t.Error("dashboard should contain profile name")
	}
	if !strings.Contains(out, "beta") {
		t.Error("dashboard should contain second profile")
	}
}

var _ = time.Second

// TestUIWidgetTree builds the interactive dashboard's widget tree and renders
// one snapshot without a terminal. It guards against panics in construction
// and in the render helpers that the live dashboard calls every two seconds.
func TestUIWidgetTree(t *testing.T) {
	ui := NewUI()
	ui.app = tview.NewApplication()
	ui.buildUI()

	statuses := map[string]*StatusInfo{
		"main": {
			Name: "main", State: "running", PID: 4242,
			Addr: "0.0.0.0:7777", ControlPort: 7778,
			Uptime: 90 * time.Second, MemMB: 128.5, CPUPercent: 7.5,
			HealthOK: true, MatchState: "Running", Tick: 12345, TickRate: 30.0,
			Players: 3, Ships: 3, Connections: 4, Entities: 120,
		},
	}
	rows := []ProfileRow{
		{Name: "main", State: "running", PID: 4242, MemMB: 128.5, CPU: 7.5, ControlPort: 7778},
		{Name: "beta", State: "stopped", ControlPort: 7779},
	}
	ui.UpdateProfiles(rows, statuses)
	ui.renderAll()
	ui.renderHeader()
	ui.renderDetails()
	ui.renderLog()
	ui.renderStatus()
	ui.AddLog("hello from the log pane")
	ui.SetOK("started")
	ui.SetError("boom")
	ui.SetStatus("info")

	if got := ui.profileList.GetItemCount(); got != 2 {
		t.Errorf("profile list should have 2 items, got %d", got)
	}
	if ui.SelectedProfile() != "main" {
		t.Errorf("first profile should be selected, got %q", ui.SelectedProfile())
	}
}

var _ = tview.NewApplication

// TestDashboardEventLoopDoesNotDeadlock runs a real tview Application on a
// SimulationScreen and drives the handlers that used to call the blocking
// QueueUpdateDraw from inside the event loop: Enter in the command line, F3
// (action with no selection) and F5. A deadlock shows up as a timeout.
func TestDashboardEventLoopDoesNotDeadlock(t *testing.T) {
	screen := tcell.NewSimulationScreen("UTF-8")
	if err := screen.Init(); err != nil {
		t.Fatalf("screen.Init: %v", err)
	}
	app := tview.NewApplication().SetScreen(screen)

	ui := NewUI()
	ui.app = app
	ui.buildUI()
	app.SetRoot(ui.pages, true)
	app.SetFocus(ui.cmdInput)
	ui.mu.Lock()
	ui.started = true
	ui.running = true
	ui.mu.Unlock()

	commandRan := make(chan string, 1)
	ui.onCommand = func(line string) (string, error) {
		commandRan <- line
		return "", nil
	}
	refreshed := make(chan struct{}, 1)
	ui.onRefresh = func() {
		select {
		case refreshed <- struct{}{}:
		default:
		}
	}

	runDone := make(chan struct{})
	go func() {
		defer close(runDone)
		_ = app.Run()
	}()
	t.Cleanup(func() {
		app.Stop()
		select {
		case <-runDone:
		case <-time.After(5 * time.Second):
		}
	})

	// Barrier: QueueUpdateDraw from this (non-event-loop) goroutine proves
	// the loop is running and is executed as soon as it is idle.
	barrier := make(chan struct{})
	go func() {
		app.QueueUpdateDraw(func() { close(barrier) })
	}()
	select {
	case <-barrier:
	case <-time.After(5 * time.Second):
		t.Fatal("the application event loop did not start")
	}

	app.QueueUpdateDraw(func() { ui.cmdInput.SetText("help") })
	screen.InjectKey(tcell.KeyEnter, 0, tcell.ModNone)
	select {
	case got := <-commandRan:
		if got != "help" {
			t.Errorf("command = %q, want %q", got, "help")
		}
	case <-time.After(5 * time.Second):
		t.Fatal("Enter deadlocked the event loop")
	}

	// F3 with an empty profile list hits the SetError path; F5 afterwards
	// proves the loop is still processing events.
	screen.InjectKey(tcell.KeyF3, 0, tcell.ModNone)
	screen.InjectKey(tcell.KeyF5, 0, tcell.ModNone)
	select {
	case <-refreshed:
	case <-time.After(5 * time.Second):
		t.Fatal("F3/F5 deadlocked the event loop")
	}
}

// The table widths are measured in runes; padding must agree, or a Cyrillic
// name gets no padding at all (two bytes per character).
func TestPadRightCountsRunes(t *testing.T) {
	if got := padRight("Ж", 3); got != "Ж  " {
		t.Errorf("padRight(Ж, 3) = %q, want %q", got, "Ж  ")
	}
	if got := padRight("ЖУК", 2); got != "ЖУК" {
		t.Errorf("a string already at width must pass through, got %q", got)
	}
}
