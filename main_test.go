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

	got := make(map[string]ServerTarget, len(targets))
	for _, target := range targets {
		got[target.ServerID] = target
	}

	want := map[string]ServerTarget{
		"custom-1": {ServerID: "custom-1", ModsDir: filepath.Join(root, "server-1", "mods")},
		"server-2": {ServerID: "server-2", PluginsDir: filepath.Join(root, "server-2", "plugins")},
		"server-3": {
			ServerID:   "server-3",
			ModsDir:    filepath.Join(root, "server-3", "mods"),
			PluginsDir: filepath.Join(root, "server-3", "plugins"),
		},
		"single": {ServerID: "single", ModsDir: filepath.Join(single, "mods")},
	}

	if len(got) != len(want) {
		t.Fatalf("got %d targets (%v), want %d (%v)", len(got), got, len(want), want)
	}
	for id, wantTarget := range want {
		gotTarget, ok := got[id]
		if !ok {
			t.Errorf("missing serverId %q", id)
			continue
		}
		if gotTarget.ModsDir != wantTarget.ModsDir || gotTarget.PluginsDir != wantTarget.PluginsDir {
			t.Errorf("serverId %q = {modsDir:%q pluginsDir:%q}, want {modsDir:%q pluginsDir:%q}",
				id, gotTarget.ModsDir, gotTarget.PluginsDir, wantTarget.ModsDir, wantTarget.PluginsDir)
		}
	}
}

func TestScanServer_HybridSingleInventory(t *testing.T) {
	tmp := t.TempDir()
	folder := filepath.Join(tmp, "HybridServer")
	modsDir := filepath.Join(folder, "mods")
	pluginsDir := filepath.Join(folder, "plugins")
	if err := os.MkdirAll(modsDir, 0o755); err != nil {
		t.Fatalf("mkdir mods: %v", err)
	}
	if err := os.MkdirAll(pluginsDir, 0o755); err != nil {
		t.Fatalf("mkdir plugins: %v", err)
	}
	if err := os.WriteFile(filepath.Join(modsDir, "forge-mod.jar"), []byte("mod-bytes"), 0o644); err != nil {
		t.Fatalf("write mod jar: %v", err)
	}
	if err := os.WriteFile(filepath.Join(pluginsDir, "EssentialsX.jar"), []byte("plugin-bytes"), 0o644); err != nil {
		t.Fatalf("write plugin jar: %v", err)
	}

	targets := discoverDirTargets("HybridServer", folder)
	if len(targets) != 1 {
		t.Fatalf("got %d targets (%v), want 1", len(targets), targets)
	}
	target := targets[0]
	if target.ServerID != "HybridServer" || target.ModsDir != modsDir || target.PluginsDir != pluginsDir {
		t.Fatalf("unexpected target: %+v", target)
	}

	cache := map[string]LocalCacheEntry{}
	inv, err := scanServer(target, cache)
	if err != nil {
		t.Fatalf("scanServer: %v", err)
	}
	if inv.ServerID != "HybridServer" {
		t.Fatalf("serverId = %q, want HybridServer", inv.ServerID)
	}
	wantMods := []struct{ kind, filename string }{
		{"mod", "forge-mod.jar"},
		{"plugin", "EssentialsX.jar"},
	}
	if len(inv.Mods) != len(wantMods) {
		t.Fatalf("got %d mods (%+v), want %d", len(inv.Mods), inv.Mods, len(wantMods))
	}
	for i, wantMod := range wantMods {
		if inv.Mods[i].Kind != wantMod.kind || inv.Mods[i].Filename != wantMod.filename {
			t.Errorf("mods[%d] = {kind:%q filename:%q}, want {kind:%q filename:%q}",
				i, inv.Mods[i].Kind, inv.Mods[i].Filename, wantMod.kind, wantMod.filename)
		}
	}
	payload, err := json.Marshal(inv)
	if err != nil {
		t.Fatalf("marshal: %v", err)
	}
	if !strings.Contains(string(payload), `"kind":"plugin"`) {
		t.Errorf("expected serialized plugin kind in payload: %s", payload)
	}

	cachedInv, err := scanServer(target, cache)
	if err != nil {
		t.Fatalf("scanServer cached: %v", err)
	}
	if cachedInv.InventoryHash != inv.InventoryHash {
		t.Fatalf("cached inventoryHash = %q, want %q", cachedInv.InventoryHash, inv.InventoryHash)
	}
	if len(cachedInv.Mods) != len(wantMods) ||
		cachedInv.Mods[0].Kind != "mod" || cachedInv.Mods[1].Kind != "plugin" {
		t.Fatalf("cached scan lost item kinds: %+v", cachedInv.Mods)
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
