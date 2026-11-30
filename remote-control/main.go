package main

import (
	"bufio"
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"
)

const (
	defaultBridge = "127.0.0.1:47621"
	defaultHTTP   = "127.0.0.1:47620"
	maxRPCLine    = 32 << 20
)

func main() {
	log.SetFlags(0)
	var err error
	switch {
	case len(os.Args) == 2 && os.Args[1] == "serve":
		err = serve()
	case len(os.Args) >= 4 && os.Args[1] == "bridge" && os.Args[2] == "--":
		err = bridge(os.Args[3:])
	case len(os.Args) == 2 && os.Args[1] == "token":
		fmt.Println(randomID(32))
	default:
		err = errors.New("usage: orbit-remote serve | token | bridge -- <executable> <args...>")
	}
	if err != nil {
		log.Fatal(err)
	}
}

func randomID(size int) string {
	data := make([]byte, size)
	if _, err := rand.Read(data); err != nil {
		panic("system random source unavailable")
	}
	return hex.EncodeToString(data)
}

func envOr(name, fallback string) string {
	if val := os.Getenv(name); val != "" {
		return val
	}
	return fallback
}

func tokenOK(given, want string) bool {
	a, b := sha256.Sum256([]byte(given)), sha256.Sum256([]byte(want))
	return subtle.ConstantTimeCompare(a[:], b[:]) == 1
}

func proof(token, role, nonce string) string {
	mac := hmac.New(sha256.New, []byte(token))
	mac.Write([]byte(role + ":" + nonce))
	return hex.EncodeToString(mac.Sum(nil))
}

func loopback(address string) bool {
	host, _, err := net.SplitHostPort(address)
	ip := net.ParseIP(host)
	return err == nil && ip != nil && ip.IsLoopback()
}

func serve() error {
	bridgeToken := os.Getenv("ORBIT_REMOTE_BRIDGE_TOKEN")
	mobileToken := os.Getenv("ORBIT_REMOTE_TOKEN")
	if len(bridgeToken) < 32 || len(mobileToken) < 32 || tokenOK(bridgeToken, mobileToken) {
		return errors.New("configure distinct bridge and mobile tokens, each at least 32 characters")
	}
	bridgeAddress := envOr("ORBIT_REMOTE_BRIDGE_ADDR", defaultBridge)
	httpAddress := envOr("ORBIT_REMOTE_HTTP_ADDR", defaultHTTP)
	certPath, keyPath := os.Getenv("ORBIT_REMOTE_TLS_CERT"), os.Getenv("ORBIT_REMOTE_TLS_KEY")
	if !loopback(bridgeAddress) {
		return errors.New("the desktop bridge requires a numeric loopback address")
	}
	if (certPath == "") != (keyPath == "") || (!loopback(httpAddress) && certPath == "") {
		return errors.New("HTTP requires TLS on non-loopback addresses")
	}
	listener, err := net.Listen("tcp", bridgeAddress)
	if err != nil {
		return err
	}
	defer listener.Close()
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	hub := newHub(ctx)
	go func() {
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			go hub.acceptDesktop(conn, bridgeToken)
		}
	}()
	server := &http.Server{
		Addr: httpAddress, Handler: hub.api(mobileToken), ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout: 10 * time.Second, WriteTimeout: 35 * time.Second, IdleTimeout: time.Minute,
		MaxHeaderBytes: 16 << 10, BaseContext: func(net.Listener) context.Context { return ctx },
	}
	defer server.Close()
	go func() {
		<-ctx.Done()
		server.Close()
		listener.Close()
	}()
	log.Printf("Orbit Remote listening on %s", httpAddress)
	if certPath != "" {
		err = server.ListenAndServeTLS(certPath, keyPath)
	} else {
		err = server.ListenAndServe()
	}
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}

type desktopHello struct {
	Proof string   `json:"proof"`
	Cwd   string   `json:"cwd"`
	Argv  []string `json:"argv"`
	Env   []string `json:"env"`
}

type desktopAck struct {
	OK    bool   `json:"ok"`
	Error string `json:"error,omitempty"`
}

func childEnv(environ []string) []string {
	clean := make([]string, 0, len(environ))
	for _, entry := range environ {
		name, _, _ := strings.Cut(entry, "=")
		if !strings.HasPrefix(strings.ToUpper(name), "ORBIT_REMOTE_") {
			clean = append(clean, entry)
		}
	}
	return clean
}

func bridge(args []string) error {
	address := envOr("ORBIT_REMOTE_BRIDGE_ADDR", defaultBridge)
	if !loopback(address) {
		return errors.New("the desktop bridge requires a numeric loopback address")
	}
	token := os.Getenv("ORBIT_REMOTE_BRIDGE_TOKEN")
	if len(token) < 32 {
		return errors.New("ORBIT_REMOTE_BRIDGE_TOKEN is missing or too short")
	}
	// Look up using Orbit's augmented PATH, before transferring argv to the daemon.
	program, err := exec.LookPath(args[0])
	if err != nil {
		return err
	}
	program, err = filepath.Abs(program)
	if err != nil {
		return err
	}
	args, err = managedArgv(program, args[1:])
	if err != nil {
		return err
	}
	cwd, err := os.Getwd()
	if err != nil {
		return err
	}
	conn, err := net.DialTimeout("tcp", address, 3*time.Second)
	if err != nil {
		return fmt.Errorf("connect to Orbit Remote service: %w", err)
	}
	defer conn.Close()
	conn.SetDeadline(time.Now().Add(5 * time.Second))
	reader := bufio.NewReader(conn)
	nonce := randomID(32)
	if _, err := fmt.Fprintln(conn, nonce); err != nil {
		return err
	}
	challenge, err := reader.ReadSlice('\n')
	if err != nil || !tokenOK(strings.TrimSuffix(string(challenge), "\n"), proof(token, "server", nonce)) {
		return errors.New("could not authenticate the Orbit Remote service")
	}
	challengeNonce, err := reader.ReadSlice('\n')
	if err != nil || len(challengeNonce) != 65 {
		return errors.New("invalid service challenge")
	}
	hello := desktopHello{proof(token, "desktop", strings.TrimSuffix(string(challengeNonce), "\n")), cwd, args, childEnv(os.Environ())}
	if err := json.NewEncoder(conn).Encode(hello); err != nil {
		return err
	}
	line, err := reader.ReadSlice('\n')
	if err != nil {
		return fmt.Errorf("start managed Pi: %w", err)
	}
	var ack desktopAck
	if json.Unmarshal(line, &ack) != nil || !ack.OK {
		return fmt.Errorf("start managed Pi: %s", ack.Error)
	}
	conn.SetDeadline(time.Time{})
	go func() {
		io.Copy(conn, os.Stdin)
		conn.(*net.TCPConn).CloseWrite()
	}()
	_, err = io.Copy(os.Stdout, reader)
	return err
}

// On Windows the standard npm shim is a batch file. Resolve its package
// entry point and launch Node with argv to avoid a command-shell round trip.
func managedArgv(program string, args []string) ([]string, error) {
	ext := strings.ToLower(filepath.Ext(program))
	if runtime.GOOS != "windows" || (ext != ".cmd" && ext != ".bat" && ext != ".ps1") {
		return append([]string{program}, args...), nil
	}
	if !strings.EqualFold(strings.TrimSuffix(filepath.Base(program), filepath.Ext(program)), "pi") {
		return nil, errors.New("managed Windows launch requires a native executable or the npm Pi shim")
	}
	node, err := exec.LookPath("node.exe")
	if err != nil {
		return nil, err
	}
	node, err = filepath.Abs(node)
	if err != nil {
		return nil, err
	}
	dir := filepath.Dir(program)
	for _, modules := range []string{filepath.Join(dir, "node_modules"), filepath.Dir(dir)} {
		packageDir := filepath.Join(modules, "@earendil-works", "pi-coding-agent")
		data, err := os.ReadFile(filepath.Join(packageDir, "package.json"))
		if err != nil {
			continue
		}
		var manifest struct { Bin map[string]string `json:"bin"` }
		if json.Unmarshal(data, &manifest) != nil || !filepath.IsLocal(manifest.Bin["pi"]) {
			continue
		}
		entry := filepath.Join(packageDir, manifest.Bin["pi"])
		return append([]string{node, entry}, args...), nil
	}
	return nil, errors.New("could not find the Pi npm package next to its Windows shim")
}

func scanner(reader io.Reader, limit int) *bufio.Scanner {
	s := bufio.NewScanner(reader)
	s.Buffer(make([]byte, 4096), limit)
	return s
}
