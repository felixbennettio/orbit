package main

import (
	"encoding/json"
	"io"
	"net/http"
	"strconv"
	"strings"
	"time"
)

type batch struct {
	Events   []event   `json:"events"`
	Cursor   uint64    `json:"cursor"`
	Reset    bool      `json:"reset"`
	Active   bool      `json:"active"`
	Approval *approval `json:"approval"`
}

func (h *hub) api(token string) http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /v1/sessions", func(w http.ResponseWriter, r *http.Request) {
		respond(w, struct {
			Sessions []summary `json:"sessions"`
		}{h.summaries()})
	})
	mux.HandleFunc("GET /v1/sessions/{id}/events", h.forSession(events))
	mux.HandleFunc("POST /v1/sessions/{id}/commands", h.forSession(command))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		provided, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
		if !ok || !tokenOK(provided, token) {
			w.Header().Set("WWW-Authenticate", "Bearer")
			http.Error(w, "invalid access token", http.StatusUnauthorized)
			return
		}
		mux.ServeHTTP(w, r)
	})
}

func respond(w http.ResponseWriter, value any) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(value)
}

func (h *hub) forSession(next func(*session, http.ResponseWriter, *http.Request)) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		h.mu.Lock()
		var s *session
		for _, candidate := range h.sessions {
			candidate.mu.Lock()
			match := candidate.apiID() == r.PathValue("id")
			candidate.mu.Unlock()
			if match {
				s = candidate
				break
			}
		}
		h.mu.Unlock()
		if s == nil {
			http.Error(w, "session not found", http.StatusNotFound)
			return
		}
		next(s, w, r)
	}
}

func (s *session) apiID() string {
	if s.publicID != "" {
		return s.publicID
	}
	return s.id
}

func events(s *session, w http.ResponseWriter, r *http.Request) {
	after, err := strconv.ParseUint(r.URL.Query().Get("after"), 10, 64)
	if err != nil && r.URL.Query().Has("after") {
		http.Error(w, "invalid cursor", http.StatusBadRequest)
		return
	}
	s.mu.Lock()
	changed, seq, active := s.changed, s.seq, s.active
	s.mu.Unlock()
	if after != 0 && after == seq && active {
		timer := time.NewTimer(18 * time.Second)
		defer timer.Stop()
		select {
		case <-changed:
		case <-timer.C:
		case <-r.Context().Done():
			return
		}
	}
	s.mu.Lock()
	if s.apiID() != r.PathValue("id") {
		s.mu.Unlock()
		http.Error(w, "session changed", http.StatusNotFound)
		return
	}
	result := batch{Events: []event{}, Cursor: s.seq, Active: s.active, Approval: s.approval}
	if after > s.seq || (len(s.events) > 0 && after < s.events[0].Seq-1) {
		result.Reset = true
		after = 0
	}
	for _, entry := range s.events {
		if entry.Seq > after {
			result.Events = append(result.Events, entry)
		}
	}
	s.mu.Unlock()
	respond(w, result)
}

type commandInput struct {
	Action     string `json:"action"`
	Text       string `json:"text"`
	ApprovalID string `json:"approvalId"`
}

func command(s *session, w http.ResponseWriter, r *http.Request) {
	r.Body = http.MaxBytesReader(w, r.Body, 64<<10)
	decoder := json.NewDecoder(r.Body)
	decoder.DisallowUnknownFields()
	var request commandInput
	if decoder.Decode(&request) != nil || decoder.Decode(new(any)) != io.EOF {
		http.Error(w, "invalid command body", http.StatusBadRequest)
		return
	}
	if request.Action == "approve" || request.Action == "deny" {
		decide(s, w, r.PathValue("id"), request)
		return
	}
	msg := map[string]any{"id": "remote-" + randomID(12)}
	switch request.Action {
	case "prompt", "queue", "steer":
		if strings.TrimSpace(request.Text) == "" {
			http.Error(w, "message is empty", http.StatusBadRequest)
			return
		}
		msg["type"] = request.Action
		msg["message"] = request.Text
		if request.Action == "queue" {
			msg["type"] = "follow_up"
		}
	case "stop":
		msg["type"] = "abort"
	default:
		http.Error(w, "unknown action", http.StatusBadRequest)
		return
	}
	id := msg["id"].(string)
	line, _ := json.Marshal(msg)
	result := make(chan rpc, 1)
	s.mu.Lock()
	if s.pendingSwitch != "" || s.apiID() != r.PathValue("id") {
		s.mu.Unlock()
		http.Error(w, "session changed", http.StatusConflict)
		return
	}
	if len(s.pending) >= 16 {
		s.mu.Unlock()
		http.Error(w, "too many pending commands", http.StatusTooManyRequests)
		return
	}
	err := s.write(line)
	if err == nil {
		s.pending[id] = result
		if request.Action != "stop" {
			s.hasInput = true
		}
	}
	s.mu.Unlock()
	if err != nil {
		http.Error(w, "Pi session is unavailable", http.StatusServiceUnavailable)
		return
	}
	defer func() {
		s.mu.Lock()
		delete(s.pending, id)
		s.mu.Unlock()
	}()
	timer := time.NewTimer(8 * time.Second)
	defer timer.Stop()
	select {
	case reply := <-result:
		if reply.Success {
			w.WriteHeader(http.StatusNoContent)
			return
		}
		http.Error(w, "Pi could not accept this action in the current session state", http.StatusConflict)
	case <-timer.C:
		http.Error(w, "Pi has not confirmed the action. Check the session before retrying.", http.StatusGatewayTimeout)
	case <-r.Context().Done():
	}
}

func decide(s *session, w http.ResponseWriter, sessionID string, request commandInput) {
	s.mu.Lock()
	defer s.mu.Unlock()
	a := s.approval
	if s.pendingSwitch != "" || s.apiID() != sessionID || a == nil || a.ID != request.ApprovalID ||
		(request.Action == "approve" && !a.Allow) || (request.Action == "deny" && !a.Deny) {
		http.Error(w, "approval no longer available", http.StatusConflict)
		return
	}
	value := "Deny"
	if request.Action == "approve" {
		value = "Allow once"
	}
	line, _ := json.Marshal(map[string]string{"type": "extension_ui_response", "id": a.ID, "value": value})
	if s.write(line) != nil {
		http.Error(w, "Pi session is unavailable", http.StatusServiceUnavailable)
		return
	}
	s.approval, s.approvalWire = nil, nil
	s.append("status", "Permission decision sent: "+value)
	// Retire the matching inline card on the desktop as soon as Pi accepts the
	// input. The guard still owns the decision and rechecks live policy.
	s.sendApprovalRetirement(a.Title)
	w.WriteHeader(http.StatusNoContent)
}

func (s *session) sendApprovalRetirement(title string) {
	if s.attached == nil {
		return
	}
	line, _ := json.Marshal(map[string]string{
		"type": "extension_ui_request", "method": "setStatus",
		"statusKey": "orbit:approval-cancel", "statusText": title,
	})
	s.attached.SetWriteDeadline(time.Now().Add(time.Second))
	if _, err := s.attached.Write(append(line, '\n')); err != nil {
		s.attached.Close()
	}
}
