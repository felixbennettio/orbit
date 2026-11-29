package main

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

const testToken = "fake-test-token-exclusively-for-local-httptest"

func TestTranscriptAndApproval(t *testing.T) {
	h := newHub(context.Background())
	var input strings.Builder
	s := &session{id: "sample", active: true, stdin: &testPipe{&input}, changed: make(chan struct{}), pending: make(map[string]chan rpc)}
	h.sessions[s.id] = s
	for _, line := range []string{
		`{"type":"message_start","message":{"role":"user","content":[{"type":"text","text":"Desktop prompt"}]}}`,
		`{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"private"}}`,
		`{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"Reply"}}`,
		`{"type":"extension_ui_request","method":"select","id":"review-1","title":"[orbit-guard] bash\techo demo","options":["Allow once","Always allow this tool","Deny"]}`,
	} {
		var msg rpc
		if err := json.Unmarshal([]byte(line), &msg); err != nil {
			t.Fatal(err)
		}
		s.observe(msg)
	}
	service := h.api(testToken)
	unauthorized := httptest.NewRecorder()
	service.ServeHTTP(unauthorized, httptest.NewRequest("GET", "/v1/sessions", nil))
	if unauthorized.Code != http.StatusUnauthorized {
		t.Fatal("unauthenticated session list was allowed")
	}
	list := apiRequest(service, "GET", "/v1/sessions/sample/events?after=0", "")
	var result batch
	if err := json.Unmarshal(list.Body.Bytes(), &result); err != nil {
		t.Fatal(err)
	}
	if len(result.Events) < 2 || result.Events[0].Text != "Desktop prompt" || result.Events[1].Text != "Reply" || strings.Contains(list.Body.String(), "private") {
		t.Fatal("visible transcript does not match Orbit events")
	}
	if result.Approval == nil || !result.Approval.Allow || !result.Approval.Deny {
		t.Fatal("guard options unavailable")
	}
	decision := `{"action":"approve","approvalId":"review-1"}`
	if code := apiRequest(service, "POST", "/v1/sessions/sample/commands", decision).Code; code != http.StatusNoContent {
		t.Fatalf("approval status = %d", code)
	}
	if code := apiRequest(service, "POST", "/v1/sessions/sample/commands", decision).Code; code != http.StatusConflict {
		t.Fatalf("replayed approval status = %d", code)
	}
	if got := input.String(); !strings.Contains(got, `"value":"Allow once"`) || strings.Count(got, "extension_ui_response") != 1 {
		t.Fatal("incorrect approval response wire")
	}
}

type testPipe struct{ io.Writer }

func (*testPipe) Close() error { return nil }

func apiRequest(service http.Handler, method, path, body string) *httptest.ResponseRecorder {
	r := httptest.NewRequest(method, path, strings.NewReader(body))
	r.Header.Set("Authorization", "Bearer "+testToken)
	w := httptest.NewRecorder()
	service.ServeHTTP(w, r)
	return w
}

// CI uses the same actual Pi release as the Orbit desktop compatibility workflow.
func TestRealPiRPC(t *testing.T) {
	program := os.Getenv("ORBIT_REMOTE_TEST_PI")
	if program == "" {
		t.Skip("set ORBIT_REMOTE_TEST_PI to the Pi runtime")
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	h := newHub(ctx)
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil { t.Fatal(err) }
	defer ln.Close()
	go func() {
		if c, err := ln.Accept(); err == nil { h.acceptDesktop(c, testToken) }
	}()
	conn, err := net.Dial("tcp", ln.Addr().String())
	if err != nil { t.Fatal(err) }
	defer conn.Close()
	conn.SetDeadline(time.Now().Add(20 * time.Second))
	dir := t.TempDir()
	reader := bufio.NewReader(conn)
	nonce := randomID(32)
	fmt.Fprintln(conn, nonce)
	auth, err := reader.ReadString('\n')
	if err != nil || !tokenOK(strings.TrimSpace(auth), proof(testToken, "server", nonce)) { t.Fatal("daemon mutual authentication failed") }
	serverNonce, err := reader.ReadString('\n')
	if err != nil { t.Fatal(err) }
	env := append(os.Environ(), "PI_CODING_AGENT_DIR="+filepath.Join(dir,"agent"), "PI_SKIP_VERSION_CHECK=1")
	hello := desktopHello{proof(testToken, "desktop", strings.TrimSpace(serverNonce)), dir, []string{program, "--mode", "rpc", "--no-session", "--no-approve"}, env}
	if err := json.NewEncoder(conn).Encode(hello); err != nil { t.Fatal(err) }
	ackLine, err := reader.ReadBytes('\n')
	var ack desktopAck
	if err != nil || json.Unmarshal(ackLine, &ack) != nil || !ack.OK { t.Fatalf("Pi startup handshake failed: %v", err) }
	fmt.Fprintln(conn, `{"type":"get_state","id":"orbit-1"}`)
	var response rpc
	for response.ID != "orbit-1" {
		line, err := reader.ReadBytes('\n')
		if err != nil { t.Fatal(err) }
		if err := json.Unmarshal(line, &response); err != nil { t.Fatal(err) }
	}
	if response.Type != "response" || !response.Success { t.Fatal("Pi rejected get_state") }
	sessions := h.summaries()
	if len(sessions) != 1 || !sessions[0].Active { t.Fatal("desktop activity is not visible to the companion") }
	conn.Close()
	endpoint := "/v1/sessions/" + sessions[0].ID + "/commands"
	if got := apiRequest(h.api(testToken), "POST", endpoint, `{"action":"stop"}`).Code; got != http.StatusNoContent {
		t.Fatalf("detached actual Pi RPC status = %d", got)
	}
}
