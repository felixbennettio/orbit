package main

import (
	"encoding/json"
	"net"
	"path/filepath"
	"time"
)

// Orbit opens an existing transcript with switch_session on a fresh Pi.
// When that transcript is already held by a detached local Pi, move the
// desktop connection to that Pi. Never start a second writer to the same file.
func (h *hub) handleSwitch(current *session, conn net.Conn, line []byte) *session {
	var request rpc
	if !current.localPi || json.Unmarshal(line, &request) != nil || request.Type != "switch_session" ||
		request.ID == "" || !filepath.IsAbs(request.SessionPath) {
		return nil
	}
	path := cleanSessionPath(request.SessionPath)
	h.mu.Lock()
	defer h.mu.Unlock()
	for _, candidate := range h.sessions {
		if candidate == current || !candidate.localPi {
			continue
		}
		candidate.mu.Lock()
		if !candidate.active || (candidate.path != path && candidate.pendingPath != path) {
			candidate.mu.Unlock()
			continue
		}
		if candidate.attached != nil || candidate.cwd != current.cwd || candidate.program != current.program ||
			candidate.pendingSwitch != "" || !current.canYield() {
			candidate.mu.Unlock()
			current.mu.Lock()
			current.sendDesktopLocked(switchReply(request.ID, false))
			current.mu.Unlock()
			return current
		}
		current.mu.Lock()
		current.attached = nil
		candidate.desktopPrefix = current.desktopPrefix
		current.cmd.Process.Kill()
		delete(h.sessions, current.id)
		current.mu.Unlock()

		candidate.attached = conn
		candidate.sendDesktopLocked(switchReply(request.ID, true))
		if candidate.approval != nil && len(candidate.approvalWire) != 0 {
			candidate.sendDesktopLocked(candidate.approvalWire)
		}
		candidate.mu.Unlock()
		return candidate
	}
	current.mu.Lock()
	current.pendingPath, current.pendingSwitch = path, current.desktopPrefix+request.ID
	current.mu.Unlock()
	return nil
}

// Only the fresh Pi created to open a transcript can be discarded. A desktop
// switching away from an existing transcript must leave that transcript intact.
func (s *session) canYield() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return !s.hasInput && s.pendingSwitch == "" && len(s.events) == 0
}

func cleanSessionPath(path string) string {
	if canonical, err := filepath.EvalSymlinks(path); err == nil {
		return canonical
	}
	return filepath.Clean(path)
}

func switchReply(id string, success bool) []byte {
	reply := map[string]any{"type": "response", "id": id, "command": "switch_session", "success": success}
	if success {
		reply["data"] = map[string]bool{"cancelled": false}
	} else {
		reply["error"] = "This transcript is already open in a managed Pi session."
	}
	line, _ := json.Marshal(reply)
	return line
}

func (s *session) sendDesktopLocked(line []byte) {
	if s.attached == nil {
		return
	}
	s.attached.SetWriteDeadline(time.Now().Add(2 * time.Second))
	if _, err := s.attached.Write(append(append([]byte(nil), line...), '\n')); err != nil {
		s.attached.Close()
	}
}

func withRPCID(line []byte, id string) []byte {
	var data map[string]json.RawMessage
	if json.Unmarshal(line, &data) != nil || data == nil {
		return line
	}
	data["id"], _ = json.Marshal(id)
	updated, err := json.Marshal(data)
	if err != nil {
		return line
	}
	return updated
}
