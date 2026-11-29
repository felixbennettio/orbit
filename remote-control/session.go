package main

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

const maxSessions = 32
const maxEvents = 512
const maxEventText = 8192

type event struct {
	Seq  uint64 `json:"seq"`
	Kind string `json:"kind"`
	Text string `json:"text"`
}

type approval struct {
	ID    string `json:"id"`
	Title string `json:"title"`
	Allow bool   `json:"allow"`
	Deny  bool   `json:"deny"`
}

type summary struct {
	ID     string `json:"id"`
	Label  string `json:"label"`
	Active bool   `json:"active"`
}

type session struct {
	id, label string
	created   time.Time
	stdin     io.WriteCloser

	// Writes are serialized with approval updates from Pi and both clients.
	mu       sync.Mutex
	attached net.Conn
	active   bool
	changed  chan struct{}
	seq      uint64
	events   []event
	approval *approval
	pending  map[string]chan rpc
}

type hub struct {
	ctx      context.Context
	mu       sync.Mutex
	sessions map[string]*session
}

func newHub(ctx context.Context) *hub {
	return &hub{ctx: ctx, sessions: make(map[string]*session)}
}

func (h *hub) acceptDesktop(conn net.Conn, token string) {
	defer conn.Close()
	conn.SetDeadline(time.Now().Add(5 * time.Second))
	reader := bufio.NewReaderSize(conn, 1<<20)
	clientNonce, err := reader.ReadSlice('\n')
	if err != nil || len(clientNonce) != 65 {
		return
	}
	serverNonce := randomID(32)
	if _, err := fmt.Fprintf(conn, "%s\n%s\n", proof(token, "server", strings.TrimSuffix(string(clientNonce), "\n")), serverNonce); err != nil {
		return
	}
	line, err := reader.ReadSlice('\n')
	if err != nil {
		return
	}
	var hello desktopHello
	if json.Unmarshal(line, &hello) != nil || !tokenOK(hello.Proof, proof(token, "desktop", serverNonce)) ||
		len(hello.Argv) < 1 || !filepath.IsAbs(hello.Argv[0]) || !filepath.IsAbs(hello.Cwd) {
		json.NewEncoder(conn).Encode(desktopAck{Error: "desktop bridge authentication or launch arguments rejected"})
		return
	}
	h.mu.Lock()
	if len(h.sessions) >= maxSessions {
		var oldest *session
		for _, candidate := range h.sessions {
			candidate.mu.Lock()
			closed := !candidate.active
			candidate.mu.Unlock()
			if closed && (oldest == nil || candidate.created.Before(oldest.created)) {
				oldest = candidate
			}
		}
		if oldest == nil {
			h.mu.Unlock()
			json.NewEncoder(conn).Encode(desktopAck{Error: "managed session limit reached"})
			return
		}
		delete(h.sessions, oldest.id)
	}
	cmd := exec.CommandContext(h.ctx, hello.Argv[0], hello.Argv[1:]...)
	cmd.Dir, cmd.Env = hello.Cwd, childEnv(hello.Env)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		h.mu.Unlock()
		json.NewEncoder(conn).Encode(desktopAck{Error: "managed process input unavailable"})
		return
	}
	stdout, err := cmd.StdoutPipe()
	if err == nil {
		err = cmd.Start()
	}
	if err != nil {
		h.mu.Unlock()
		stdin.Close()
		json.NewEncoder(conn).Encode(desktopAck{Error: "could not launch managed Pi"})
		return
	}
	s := &session{
		id: randomID(16), label: filepath.Base(hello.Cwd), created: time.Now(), stdin: stdin,
		attached: conn, active: true, changed: make(chan struct{}), pending: make(map[string]chan rpc),
	}
	h.sessions[s.id] = s
	h.mu.Unlock()
	if json.NewEncoder(conn).Encode(desktopAck{OK: true}) != nil {
		s.attached = nil
	}
	conn.SetDeadline(time.Time{})
	go s.readPi(cmd, stdout)
	defer func() {
		s.mu.Lock()
		s.attached = nil
		s.mu.Unlock()
	}()
	input := scanner(reader, maxRPCLine)
	for input.Scan() {
		s.desktop(input.Bytes())
	}
}

func (h *hub) summaries() []summary {
	h.mu.Lock()
	defer h.mu.Unlock()
	sessions := make([]*session, 0, len(h.sessions))
	for _, s := range h.sessions {
		sessions = append(sessions, s)
	}
	sort.Slice(sessions, func(i, j int) bool { return sessions[i].created.After(sessions[j].created) })
	items := make([]summary, 0, len(sessions))
	for _, s := range sessions {
		s.mu.Lock()
		items = append(items, summary{s.id, s.label, s.active})
		s.mu.Unlock()
	}
	return items
}

type rpc struct {
	Type       string          `json:"type"`
	ID         string          `json:"id"`
	Command    string          `json:"command"`
	Success    bool            `json:"success"`
	Method     string          `json:"method"`
	Title      string          `json:"title"`
	StatusKey  string          `json:"statusKey"`
	StatusText string          `json:"statusText"`
	Options    []string        `json:"options"`
	ToolName   string          `json:"toolName"`
	Message    json.RawMessage `json:"message"`
	Data       json.RawMessage `json:"data"`
	Delta      struct {
		Type  string `json:"type"`
		Delta string `json:"delta"`
	} `json:"assistantMessageEvent"`
}

func (s *session) signal() {
	close(s.changed)
	s.changed = make(chan struct{})
}

func (s *session) append(kind, text string) {
	if text == "" {
		return
	}
	if len(text) > maxEventText {
		text = strings.ToValidUTF8(text[:maxEventText], "") + "…"
	}
	s.seq++
	if len(s.events) == maxEvents {
		copy(s.events, s.events[1:])
		s.events = s.events[:maxEvents-1]
	}
	s.events = append(s.events, event{s.seq, kind, text})
	s.signal()
}

func (s *session) readPi(cmd *exec.Cmd, stdout io.ReadCloser) {
	input := scanner(stdout, maxRPCLine)
	for input.Scan() {
		line := input.Bytes()
		var msg rpc
		if json.Unmarshal(line, &msg) != nil {
			continue
		}
		s.mu.Lock()
		s.observe(msg)
		if msg.Type == "response" && strings.HasPrefix(msg.ID, "remote-") {
			if ch := s.pending[msg.ID]; ch != nil {
				ch <- msg
				delete(s.pending, msg.ID)
			}
			s.mu.Unlock()
			continue
		}
		conn := s.attached
		if conn != nil {
			conn.SetWriteDeadline(time.Now().Add(3 * time.Second))
			if _, err := conn.Write(append(append([]byte{}, line...), '\n')); err != nil {
				conn.Close()
			}
		}
		s.mu.Unlock()
	}
	if input.Err() != nil {
		cmd.Process.Kill()
	}
	cmd.Wait()
	s.mu.Lock()
	defer s.mu.Unlock()
	s.active = false
	s.approval = nil
	s.append("status", "Pi session ended")
	if s.attached != nil {
		s.attached.Close()
	}
}

func (s *session) observe(msg rpc) {
	switch msg.Type {
	case "message_start":
		var message struct {
			Role    string          `json:"role"`
			Content json.RawMessage `json:"content"`
		}
		if json.Unmarshal(msg.Message, &message) == nil && message.Role == "user" {
			var text string
			if json.Unmarshal(message.Content, &text) != nil {
				var blocks []struct{ Type, Text string }
				if json.Unmarshal(message.Content, &blocks) == nil {
					for _, block := range blocks {
						if block.Type == "text" {
							text += block.Text
						}
					}
				}
			}
			s.append("user", text)
		}
	case "message_update":
		if msg.Delta.Type == "text_delta" {
			s.append("assistant", msg.Delta.Delta)
		}
	case "tool_execution_start":
		s.append("tool", msg.ToolName)
	case "agent_end":
		s.approval = nil
		s.append("status", "Turn finished")
	case "extension_ui_request":
		if msg.Method == "setStatus" && msg.StatusKey == "orbit:approval-cancel" &&
			s.approval != nil && msg.StatusText == s.approval.Title {
			s.approval = nil
			s.signal()
		}
		if msg.ID != "" && msg.Method == "select" && strings.HasPrefix(msg.Title, "[orbit-guard] ") {
			a := &approval{ID: msg.ID, Title: msg.Title}
			for _, option := range msg.Options {
				a.Allow = a.Allow || option == "Allow once"
				a.Deny = a.Deny || option == "Deny"
			}
			if a.Allow || a.Deny {
				s.approval = a
				s.signal()
			}
		}
	case "response":
		if msg.Success && msg.Command == "set_session_name" {
			var name struct{ Name string `json:"name"` }
			if json.Unmarshal(msg.Data, &name) == nil && name.Name != "" {
				s.label = name.Name
			}
		}
	}
}

func (s *session) write(line []byte) error {
	if !s.active {
		return errors.New("Pi session has ended")
	}
	if pipe, ok := s.stdin.(interface{ SetWriteDeadline(time.Time) error }); ok {
		pipe.SetWriteDeadline(time.Now().Add(2 * time.Second))
	}
	_, err := s.stdin.Write(append(bytes.Clone(line), '\n'))
	return err
}

func (s *session) desktop(line []byte) {
	var msg rpc
	if json.Unmarshal(line, &msg) != nil || strings.HasPrefix(msg.ID, "remote-") {
		return
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.write(line) == nil && msg.Type == "extension_ui_response" && s.approval != nil && s.approval.ID == msg.ID {
		s.approval = nil
		s.signal()
	}
}
