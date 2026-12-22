// Package client implements a Go client for the RFS server control port.
//
// It speaks the same newline-delimited JSON protocol as `ctl` (stage 1,
// variant Б): a token hello followed by one command per line. Used by the
// supervisor to forward commands and data to the panel window.
package supervisor

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"strings"
	"time"
)

// controlReadTimeout bounds every read from the control port. The dial has
// its own 2 second timeout, but without a read deadline a server that
// accepts the connection and then never answers hung Stop, Status and
// health checks forever (Bug №767).
const controlReadTimeout = 5 * time.Second

// Client is a connection to a server's control port.
type Client struct {
	conn    net.Conn
	reader  *bufio.Reader
	token   string
	proto   uint32
	timeout time.Duration // per-read deadline; zero means none (streaming)
}

// Dial connects to the control port and performs the token hello.
func Dial(addr, token string, proto uint32) (*Client, error) {
	return DialWithTimeout(addr, token, proto, controlReadTimeout)
}

// DialWithTimeout is Dial with an explicit per-read timeout. A non-positive
// timeout removes the read deadline entirely (streaming use).
func DialWithTimeout(addr, token string, proto uint32, timeout time.Duration) (*Client, error) {
	conn, err := net.DialTimeout("tcp", addr, 2*time.Second)
	if err != nil {
		return nil, fmt.Errorf("connecting to control port %s: %w", addr, err)
	}
	c := &Client{
		conn:    conn,
		reader:  bufio.NewReader(conn),
		token:   token,
		proto:   proto,
		timeout: timeout,
	}
	if err := c.hello(); err != nil {
		conn.Close()
		return nil, fmt.Errorf("hello: %w", err)
	}
	return c, nil
}

// armRead bounds the next reads with the client's timeout.
func (c *Client) armRead() {
	if c.timeout > 0 {
		_ = c.conn.SetReadDeadline(time.Now().Add(c.timeout))
		return
	}
	_ = c.conn.SetReadDeadline(time.Time{})
}

// Close closes the connection.
func (c *Client) Close() error {
	return c.conn.Close()
}

// helloRequest builds the token hello line. The token is arbitrary text from
// the token file (it may contain quotes, backslashes or newlines), so it is
// encoded with json.Marshal instead of being pasted into a format string.
func helloRequest(token string, proto uint32) ([]byte, error) {
	req := struct {
		Hello struct {
			Token string `json:"token"`
			Proto uint32 `json:"proto"`
		} `json:"hello"`
	}{}
	req.Hello.Token = token
	req.Hello.Proto = proto
	data, err := json.Marshal(req)
	if err != nil {
		return nil, err
	}
	return append(data, '\n'), nil
}

// hello sends the token hello and reads the ack.
func (c *Client) hello() error {
	req, err := helloRequest(c.token, c.proto)
	if err != nil {
		return err
	}
	if _, err := c.conn.Write(req); err != nil {
		return err
	}
	c.armRead()
	line, err := c.reader.ReadString('\n')
	if err != nil {
		return err
	}
	var ack struct {
		OK    bool   `json:"ok"`
		Hello string `json:"hello"`
		Error struct {
			Code string `json:"code"`
			Text string `json:"text"`
		} `json:"error"`
	}
	if err := json.Unmarshal([]byte(line), &ack); err != nil {
		return fmt.Errorf("parsing hello ack: %w", err)
	}
	if ack.Hello != "ok" {
		return fmt.Errorf("hello refused: %s %s", ack.Error.Code, ack.Error.Text)
	}
	return nil
}

// Command sends a command and returns the parsed response.
func (c *Client) Command(id uint64, cmd string, args map[string]interface{}) (map[string]interface{}, error) {
	envelope := map[string]interface{}{"id": id, "cmd": cmd}
	if args != nil {
		envelope["args"] = args
	}
	data, err := json.Marshal(envelope)
	if err != nil {
		return nil, err
	}
	data = append(data, '\n')
	if _, err := c.conn.Write(data); err != nil {
		return nil, err
	}
	c.armRead()
	line, err := c.reader.ReadString('\n')
	if err != nil {
		return nil, err
	}
	return parseResponse(line)
}

// CommandRaw sends a raw command line and returns the raw response line.
func (c *Client) CommandRaw(line string) (string, error) {
	if _, err := c.conn.Write([]byte(line + "\n")); err != nil {
		return "", err
	}
	c.armRead()
	resp, err := c.reader.ReadString('\n')
	if err != nil {
		return "", err
	}
	return strings.TrimSpace(resp), nil
}

// Status sends the `status` command and returns the parsed data.
func (c *Client) Status(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "status", nil)
}

// Perf sends the `perf` command and returns the parsed data.
func (c *Client) Perf(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "perf", nil)
}

// Net sends the `net` command and returns the parsed data.
func (c *Client) Net(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "net", nil)
}

// Players sends the `players` command and returns the parsed data.
func (c *Client) Players(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "players", nil)
}

// Config sends the `config` command and returns the parsed data.
func (c *Client) Config(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "config", nil)
}

// Log sends the `log` command with optional tail and level.
func (c *Client) Log(id uint64, tail int, level string) (map[string]interface{}, error) {
	args := map[string]interface{}{}
	if tail > 0 {
		args["tail"] = tail
	}
	if level != "" {
		args["level"] = level
	}
	return c.Command(id, "log", args)
}

// Watch subscribes to the `watch` command with topics and starts reading
// events. Each event line is sent to handler until the connection closes.
func (c *Client) Watch(id uint64, topics []string, handler func(map[string]interface{})) error {
	args := map[string]interface{}{}
	if len(topics) > 0 {
		args["topics"] = topics
	}
	if _, err := c.Command(id, "watch", args); err != nil {
		return err
	}
	// Streaming: events may be arbitrarily far apart, so the read deadline
	// is dropped for the stream loop. A dead connection still ends the loop
	// with a read error.
	_ = c.conn.SetReadDeadline(time.Time{})
	for {
		line, err := c.reader.ReadString('\n')
		if err != nil {
			return err
		}
		event, err := parseEvent(line)
		if err != nil {
			continue
		}
		handler(event)
	}
}

// Say sends the `say` command (announcement to all players).
func (c *Client) Say(id uint64, text string) (map[string]interface{}, error) {
	return c.Command(id, "say", map[string]interface{}{"text": text})
}

// Kick sends the `kick` command.
func (c *Client) Kick(id uint64, player uint32, reason string) (map[string]interface{}, error) {
	return c.Command(id, "kick", map[string]interface{}{
		"player": player,
		"reason": reason,
	})
}

// Stop sends the `stop` command with optional delay seconds.
func (c *Client) Stop(id uint64, delayS uint64) (map[string]interface{}, error) {
	args := map[string]interface{}{"delay_s": delayS}
	return c.Command(id, "stop", args)
}

// Reload sends the `reload` command.
func (c *Client) Reload(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "reload", nil)
}

// Audit sends the `audit` command with optional tail.
func (c *Client) Audit(id uint64, tail int) (map[string]interface{}, error) {
	args := map[string]interface{}{}
	if tail > 0 {
		args["tail"] = tail
	}
	return c.Command(id, "audit", args)
}

// Ban sends the `ban` command (stage 3).
func (c *Client) Ban(id uint64, target, reason string) (map[string]interface{}, error) {
	args := map[string]interface{}{"target": target}
	if reason != "" {
		args["reason"] = reason
	}
	return c.Command(id, "ban", args)
}

// Unban sends the `unban` command (stage 3).
func (c *Client) Unban(id uint64, target string) (map[string]interface{}, error) {
	return c.Command(id, "unban", map[string]interface{}{"target": target})
}

// BanList sends the `banlist` command (stage 3).
func (c *Client) BanList(id uint64, tail int) (map[string]interface{}, error) {
	args := map[string]interface{}{}
	if tail > 0 {
		args["tail"] = tail
	}
	return c.Command(id, "banlist", args)
}

// EndMatch sends the `end_match` command (stage 4).
func (c *Client) EndMatch(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "end_match", nil)
}

// StartMatch sends the `start_match` command (stage 4).
func (c *Client) StartMatch(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "start_match", nil)
}

// RestartMatch sends the `restart_match` command (stage 4).
func (c *Client) RestartMatch(id uint64) (map[string]interface{}, error) {
	return c.Command(id, "restart_match", nil)
}

// parseResponse parses a single control-port response line.
func parseResponse(line string) (map[string]interface{}, error) {
	line = strings.TrimSpace(line)
	var resp struct {
		OK    bool                   `json:"ok"`
		ID    uint64                 `json:"id"`
		Data  map[string]interface{} `json:"data"`
		Error struct {
			Code string `json:"code"`
			Text string `json:"text"`
		} `json:"error"`
	}
	if err := json.Unmarshal([]byte(line), &resp); err != nil {
		return nil, fmt.Errorf("parsing response: %w", err)
	}
	if !resp.OK {
		return nil, fmt.Errorf("command refused: %s: %s", resp.Error.Code, resp.Error.Text)
	}
	return resp.Data, nil
}

// parseEvent parses a watch event line.
func parseEvent(line string) (map[string]interface{}, error) {
	line = strings.TrimSpace(line)
	var ev map[string]interface{}
	if err := json.Unmarshal([]byte(line), &ev); err != nil {
		return nil, err
	}
	return ev, nil
}

// HealthCheck performs a lightweight health check: connects, sends hello,
// sends `status`, and returns true if the server answers OK.
//
// Every read and write below is bounded by the same deadline: without it a
// server that accepts the connection and goes silent hung the check
// forever (Bug №767).
func HealthCheck(addr, token string, proto uint32, timeout time.Duration) bool {
	conn, err := net.DialTimeout("tcp", addr, timeout)
	if err != nil {
		return false
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(timeout))
	br := bufio.NewReader(conn)
	hello, err := helloRequest(token, proto)
	if err != nil {
		return false
	}
	if _, err := conn.Write(hello); err != nil {
		return false
	}
	if _, err := br.ReadString('\n'); err != nil {
		return false
	}
	req := `{"id":1,"cmd":"status"}` + "\n"
	if _, err := conn.Write([]byte(req)); err != nil {
		return false
	}
	line, err := br.ReadString('\n')
	if err != nil {
		return false
	}
	var resp struct {
		OK bool `json:"ok"`
	}
	if err := json.Unmarshal([]byte(line), &resp); err != nil {
		return false
	}
	return resp.OK
}

// ClientHealthCheck is the panel-facing alias of HealthCheck.
func ClientHealthCheck(addr, token string, proto uint32, timeout time.Duration) bool {
	return HealthCheck(addr, token, proto, timeout)
}
