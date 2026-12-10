package main

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
)

func TestResolveTargets_ScanDirs(t *testing.T) {
	tmp := t.TempDir()
	root := filepath.Join(tmp, "MinecraftServer")
	single := filepath.Join(tmp, "single")

	dirs := []string{
		filepath.Join(root, "server-1", "mods"),
		filepath.Join(root, "server-2", "plugins"),
		filepath.Join(root, "server-3", "mods"),
		filepath.Join(root, "server-3", "plugins"),
		filepath.Join(root, "vanilla", "world"),
		filepath.Join(single, "mods"),
	}
	for _, d := range dirs {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("mkdir %s: %v", d, err)
		}
	}

	cfg := Config{
		ScanDirs: []string{root, single},
		Servers: []ServerTarget{
			{
				ServerID: "custom-1",
				ModsDir:  filepath.Join(root, "server-1", "mods"),
			},
		},
	}

	targets, errs := resolveTargets(cfg)
	if len(errs) != 0 {
		t.Fatalf("unexpected errors: %v", errs)
	}

	got := make(map[string]string, len(targets))
	for _, target := range targets {
		got[target.ServerID] = target.ModsDir
	}

	want := map[string]string{
		"custom-1":         filepath.Join(root, "server-1", "mods"),
		"server-2":         filepath.Join(root, "server-2", "plugins"),
		"server-3-mods":    filepath.Join(root, "server-3", "mods"),
		"server-3-plugins": filepath.Join(root, "server-3", "plugins"),
		"single":           filepath.Join(single, "mods"),
	}

	if len(got) != len(want) {
		t.Fatalf("got %d targets (%v), want %d (%v)", len(got), got, len(want), want)
	}
	for id, wantDir := range want {
		if got[id] != wantDir {
			t.Errorf("serverId %q = %q, want %q", id, got[id], wantDir)
		}
	}
}

func TestResolveTargets_Errors(t *testing.T) {
	tmp := t.TempDir()
	rootA := filepath.Join(tmp, "root-a")
	rootB := filepath.Join(tmp, "root-b")
	missing := filepath.Join(tmp, "does-not-exist")

	for _, d := range []string{
		filepath.Join(rootA, "dup-srv", "mods"),
		filepath.Join(rootB, "dup-srv", "mods"),
	} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			t.Fatalf("mkdir %s: %v", d, err)
		}
	}

	targets, errs := resolveTargets(Config{
		ScanDirs: []string{missing, rootA, rootB},
	})

	if len(targets) != 1 || targets[0].ServerID != "dup-srv" {
		t.Fatalf("unexpected targets: %v", targets)
	}
	if len(errs) != 2 {
		t.Fatalf("got %d errors (%v), want 2", len(errs), errs)
	}
	if !strings.Contains(errs[0].Error(), "scan dir") {
		t.Errorf("expected scan dir error first, got: %v", errs[0])
	}
	if !strings.Contains(errs[1].Error(), "duplicate serverId") {
		t.Errorf("expected duplicate serverId error second, got: %v", errs[1])
	}
}

func TestPostWithChunkLoop_UnlimitedProgress(t *testing.T) {
	origDelay := partialRetryDelay
	partialRetryDelay = 0
	t.Cleanup(func() { partialRetryDelay = origDelay })

	var calls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		n := int(calls.Add(1))
		w.Header().Set("Content-Type", "application/json")
		var resp SyncResponse
		if n <= 12 {
			resp = SyncResponse{
				Status:    "partial",
				Remaining: 650 - n*50,
			}
		} else {
			resp = SyncResponse{Status: "ok"}
		}
		_ = json.NewEncoder(w).Encode(resp)
	}))
	defer srv.Close()

	err := postWithChunkLoop(srv.Client(), srv.URL, "tok", RawInventoryRequest{ServerID: "srv-1"}, 0)
	if err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	if got := calls.Load(); got != 13 {
		t.Fatalf("got %d requests, want 13", got)
	}
}

func TestPostWithChunkLoop_StalledAndInvalid(t *testing.T) {
	origDelay := partialRetryDelay
	partialRetryDelay = 0
	t.Cleanup(func() { partialRetryDelay = origDelay })

	t.Run("stalled remaining", func(t *testing.T) {
		var calls atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			calls.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(SyncResponse{Status: "partial", Remaining: 100})
		}))
		defer srv.Close()

		err := postWithChunkLoop(srv.Client(), srv.URL, "tok", RawInventoryRequest{ServerID: "srv-stall"}, 0)
		if err == nil || !strings.Contains(err.Error(), "stalled") {
			t.Fatalf("expected stalled error, got %v", err)
		}
		if got := calls.Load(); got != 2 {
			t.Fatalf("got %d requests, want 2", got)
		}
	})

	t.Run("non-positive remaining", func(t *testing.T) {
		var calls atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			calls.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(SyncResponse{Status: "partial", Remaining: 0})
		}))
		defer srv.Close()

		err := postWithChunkLoop(srv.Client(), srv.URL, "tok", RawInventoryRequest{ServerID: "srv-zero"}, 0)
		if err == nil || !strings.Contains(err.Error(), "non-positive") {
			t.Fatalf("expected non-positive error, got %v", err)
		}
		if got := calls.Load(); got != 1 {
			t.Fatalf("got %d requests, want 1", got)
		}
	})

	t.Run("explicit maxBatches cap", func(t *testing.T) {
		var calls atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			n := int(calls.Add(1))
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(SyncResponse{Status: "partial", Remaining: 300 - n*50})
		}))
		defer srv.Close()

		err := postWithChunkLoop(srv.Client(), srv.URL, "tok", RawInventoryRequest{ServerID: "srv-cap"}, 2)
		if err == nil || !strings.Contains(err.Error(), "exceeded max partial sync iterations (2)") {
			t.Fatalf("expected max iterations error, got %v", err)
		}
		if got := calls.Load(); got != 2 {
			t.Fatalf("got %d requests, want 2", got)
		}
	})
}
