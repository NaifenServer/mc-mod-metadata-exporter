package main

import (
	"archive/zip"
	"bytes"
	"crypto/sha256"
	"crypto/sha512"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"time"

	"github.com/pelletier/go-toml/v2"
)

type ModKind string

const (
	KindMod    ModKind = "mod"
	KindPlugin ModKind = "plugin"
)

type ServerTarget struct {
	ServerID   string `json:"serverId"`
	ModsDir    string `json:"modsDir,omitempty"`
	PluginsDir string `json:"pluginsDir,omitempty"`
}

type scanDir struct {
	path string
	kind ModKind
}

type Config struct {
	Endpoint          string         `json:"endpoint"`
	TokenEnv          string         `json:"tokenEnv"`
	Token             string         `json:"token,omitempty"`
	CachePath         string         `json:"cachePath"`
	ScanDirs          []string       `json:"scanDirs,omitempty"`
	Servers           []ServerTarget `json:"servers,omitempty"`
	MaxPartialBatches int            `json:"maxPartialBatches,omitempty"`
}

type RawJarMeta struct {
	LoaderHint  string  `json:"loaderHint"`
	ModID       string  `json:"modId"`
	DisplayName *string `json:"displayName"`
	Version     *string `json:"version"`
	Description *string `json:"description"`
	SideHint    string  `json:"sideHint"`
}

type RawModFile struct {
	Kind      ModKind     `json:"kind"`
	Filename  string      `json:"filename"`
	SizeBytes int64       `json:"sizeBytes"`
	SHA512    string      `json:"sha512"`
	Murmur2   uint32      `json:"murmur2"`
	JarMeta   *RawJarMeta `json:"jarMeta,omitempty"`
}

type RawInventoryRequest struct {
	ServerID      string       `json:"serverId"`
	InventoryHash string       `json:"inventoryHash"`
	ScannedAt     string       `json:"scannedAt"`
	Mods          []RawModFile `json:"mods"`
}

type LocalCacheEntry struct {
	SizeBytes int64       `json:"sizeBytes"`
	MtimeUnix int64       `json:"mtimeUnix"`
	SHA512    string      `json:"sha512"`
	Murmur2   uint32      `json:"murmur2"`
	JarMeta   *RawJarMeta `json:"jarMeta,omitempty"`
}

type SyncResponse struct {
	Status    string `json:"status"`
	Remaining int    `json:"remaining,omitempty"`
	Error     string `json:"error,omitempty"`
}

func murmur2CurseForge(data []byte) uint32 {
	const m uint32 = 0x5bd1e995
	const r uint32 = 24

	filtered := make([]byte, 0, len(data))
	for _, b := range data {
		if b != 9 && b != 10 && b != 13 && b != 32 {
			filtered = append(filtered, b)
		}
	}

	length := len(filtered)
	h := uint32(1 ^ length)
	i := 0
	for length >= 4 {
		k := uint32(filtered[i]) |
			(uint32(filtered[i+1]) << 8) |
			(uint32(filtered[i+2]) << 16) |
			(uint32(filtered[i+3]) << 24)
		k *= m
		k ^= k >> r
		k *= m
		h *= m
		h ^= k
		i += 4
		length -= 4
	}
	switch length {
	case 3:
		h ^= uint32(filtered[i+2]) << 16
		fallthrough
	case 2:
		h ^= uint32(filtered[i+1]) << 8
		fallthrough
	case 1:
		h ^= uint32(filtered[i])
		h *= m
	}
	h ^= h >> 13
	h *= m
	h ^= h >> 15
	return h
}

func strPtr(s string) *string {
	trimmed := strings.TrimSpace(s)
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

func readZipEntry(files map[string]*zip.File, name string) ([]byte, bool) {
	f, ok := files[name]
	if !ok {
		return nil, false
	}
	rc, err := f.Open()
	if err != nil {
		return nil, false
	}
	defer rc.Close()
	data, err := io.ReadAll(io.LimitReader(rc, 2<<20))
	if err != nil {
		return nil, false
	}
	return data, true
}

func manifestVersion(files map[string]*zip.File) string {
	raw, ok := readZipEntry(files, "META-INF/MANIFEST.MF")
	if !ok {
		return ""
	}
	for _, line := range strings.Split(string(raw), "\n") {
		if strings.HasPrefix(line, "Implementation-Version:") {
			return strings.TrimSpace(strings.TrimPrefix(line, "Implementation-Version:"))
		}
	}
	return ""
}

func extractJarMeta(path string) *RawJarMeta {
	zr, err := zip.OpenReader(path)
	if err != nil {
		return nil
	}
	defer zr.Close()

	files := make(map[string]*zip.File, len(zr.File))
	for _, f := range zr.File {
		files[f.Name] = f
	}

	if raw, ok := readZipEntry(files, "fabric.mod.json"); ok {
		var doc struct {
			ID          string `json:"id"`
			Name        string `json:"name"`
			Version     string `json:"version"`
			Description string `json:"description"`
			Environment string `json:"environment"`
		}
		if json.Unmarshal(raw, &doc) == nil && doc.ID != "" {
			side := "unknown"
			switch doc.Environment {
			case "server":
				side = "server_only"
			case "client":
				side = "client_only"
			}
			return &RawJarMeta{
				LoaderHint:  "fabric",
				ModID:       doc.ID,
				DisplayName: strPtr(doc.Name),
				Version:     strPtr(doc.Version),
				Description: strPtr(doc.Description),
				SideHint:    side,
			}
		}
	}

	for _, pair := range []struct {
		file   string
		loader string
	}{
		{"META-INF/neoforge.mods.toml", "neoforge"},
		{"META-INF/mods.toml", "forge"},
	} {
		if raw, ok := readZipEntry(files, pair.file); ok {
			var doc struct {
				ClientSideOnly bool `toml:"clientSideOnly"`
				Mods           []struct {
					ModID       string `toml:"modId"`
					DisplayName string `toml:"displayName"`
					Version     string `toml:"version"`
					Description string `toml:"description"`
					DisplayTest string `toml:"displayTest"`
				} `toml:"mods"`
			}
			if toml.Unmarshal(raw, &doc) == nil && len(doc.Mods) > 0 {
				m := doc.Mods[0]
				ver := strings.TrimSpace(m.Version)
				if ver == "" || ver == "${file.jarVersion}" {
					ver = manifestVersion(files)
				}
				side := "unknown"
				if doc.ClientSideOnly || m.DisplayTest == "IGNORE_SERVER_VERSION" || m.DisplayTest == "IGNORE_ALL_VERSION" || m.DisplayTest == "NONE" {
					side = "client_optional"
				}
				if m.ModID != "" {
					return &RawJarMeta{
						LoaderHint:  pair.loader,
						ModID:       m.ModID,
						DisplayName: strPtr(m.DisplayName),
						Version:     strPtr(ver),
						Description: strPtr(m.Description),
						SideHint:    side,
					}
				}
			}
		}
	}

	if raw, ok := readZipEntry(files, "quilt.mod.json"); ok {
		var doc struct {
			QuiltLoader struct {
				ID       string `json:"id"`
				Version  string `json:"version"`
				Metadata struct {
					Name        string `json:"name"`
					Description string `json:"description"`
				} `json:"metadata"`
			} `json:"quilt_loader"`
		}
		if json.Unmarshal(raw, &doc) == nil && doc.QuiltLoader.ID != "" {
			return &RawJarMeta{
				LoaderHint:  "quilt",
				ModID:       doc.QuiltLoader.ID,
				DisplayName: strPtr(doc.QuiltLoader.Metadata.Name),
				Version:     strPtr(doc.QuiltLoader.Version),
				Description: strPtr(doc.QuiltLoader.Metadata.Description),
				SideHint:    "unknown",
			}
		}
	}

	for _, yml := range []string{"paper-plugin.yml", "plugin.yml"} {
		if raw, ok := readZipEntry(files, yml); ok {
			var name, version, desc string
			for _, line := range strings.Split(string(raw), "\n") {
				trimmed := strings.TrimSpace(line)
				if strings.HasPrefix(trimmed, "name:") {
					name = strings.Trim(strings.TrimPrefix(trimmed, "name:"), " \"'")
				} else if strings.HasPrefix(trimmed, "version:") {
					version = strings.Trim(strings.TrimPrefix(trimmed, "version:"), " \"'")
				} else if strings.HasPrefix(trimmed, "description:") {
					desc = strings.Trim(strings.TrimPrefix(trimmed, "description:"), " \"'")
				}
			}
			if name != "" {
				return &RawJarMeta{
					LoaderHint:  "paper",
					ModID:       strings.ToLower(name),
					DisplayName: strPtr(name),
					Version:     strPtr(version),
					Description: strPtr(desc),
					SideHint:    "server_only",
				}
			}
		}
	}

	return nil
}

func scanServer(target ServerTarget, cache map[string]LocalCacheEntry) (RawInventoryRequest, error) {
	dirs := make([]scanDir, 0, 2)
	if target.ModsDir != "" {
		dirs = append(dirs, scanDir{path: target.ModsDir, kind: KindMod})
	}
	if target.PluginsDir != "" {
		dirs = append(dirs, scanDir{path: target.PluginsDir, kind: KindPlugin})
	}
	if len(dirs) == 0 {
		return RawInventoryRequest{}, fmt.Errorf("server %q has no mods or plugins directory", target.ServerID)
	}

	mods := make([]RawModFile, 0)
	for _, dir := range dirs {
		entries, err := os.ReadDir(dir.path)
		if err != nil {
			return RawInventoryRequest{}, err
		}
		for _, entry := range entries {
			if entry.IsDir() || !strings.EqualFold(filepath.Ext(entry.Name()), ".jar") {
				// Skip directories and non-.jar files (e.g. shaderpack .zip) silently.
				continue
			}
			absPath := filepath.Join(dir.path, entry.Name())
			info, err := entry.Info()
			if err != nil {
				return RawInventoryRequest{}, err
			}
			mtime := info.ModTime().UnixNano()
			var (
				sizeBytes int64
				shaHex    string
				mm2       uint32
				meta      *RawJarMeta
			)
			if cached, ok := cache[absPath]; ok && cached.SizeBytes == info.Size() && cached.MtimeUnix == mtime {
				sizeBytes = cached.SizeBytes
				shaHex = cached.SHA512
				mm2 = cached.Murmur2
				meta = cached.JarMeta
			} else {
				data, err := os.ReadFile(absPath)
				if err != nil {
					return RawInventoryRequest{}, err
				}
				sum := sha512.Sum512(data)
				shaHex = hex.EncodeToString(sum[:])
				mm2 = murmur2CurseForge(data)
				meta = extractJarMeta(absPath)
				sizeBytes = info.Size()

				cache[absPath] = LocalCacheEntry{
					SizeBytes: info.Size(),
					MtimeUnix: mtime,
					SHA512:    shaHex,
					Murmur2:   mm2,
					JarMeta:   meta,
				}
			}
			mods = append(mods, RawModFile{
				Kind:      dir.kind,
				Filename:  entry.Name(),
				SizeBytes: sizeBytes,
				SHA512:    shaHex,
				Murmur2:   mm2,
				JarMeta:   meta,
			})
		}
	}

	sort.Slice(mods, func(i, j int) bool {
		if mods[i].Kind != mods[j].Kind {
			return mods[i].Kind < mods[j].Kind
		}
		return mods[i].Filename < mods[j].Filename
	})

	h := sha256.New()
	for _, m := range mods {
		fmt.Fprintf(h, "%s:%s:%s\n", m.Kind, m.Filename, m.SHA512)
	}
	invHash := hex.EncodeToString(h.Sum(nil))

	return RawInventoryRequest{
		ServerID:      target.ServerID,
		InventoryHash: invHash,
		ScannedAt:     time.Now().UTC().Format(time.RFC3339),
		Mods:          mods,
	}, nil
}

func canonicalPathKey(p string) string {
	abs, err := filepath.Abs(p)
	if err != nil {
		abs = filepath.Clean(p)
	}
	if runtime.GOOS == "windows" {
		return strings.ToLower(abs)
	}
	return abs
}

func isExistingDir(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.IsDir()
}

func discoverDirTargets(serverName, serverDir string) []ServerTarget {
	modsPath := filepath.Join(serverDir, "mods")
	pluginsPath := filepath.Join(serverDir, "plugins")
	hasMods := isExistingDir(modsPath)
	hasPlugins := isExistingDir(pluginsPath)

	switch {
	case hasMods && hasPlugins:
		return []ServerTarget{{
			ServerID:   serverName,
			ModsDir:    modsPath,
			PluginsDir: pluginsPath,
		}}
	case hasMods:
		return []ServerTarget{{ServerID: serverName, ModsDir: modsPath}}
	case hasPlugins:
		return []ServerTarget{{ServerID: serverName, PluginsDir: pluginsPath}}
	default:
		return nil
	}
}

func primaryDir(modsDir, pluginsDir string) string {
	if modsDir != "" {
		return modsDir
	}
	return pluginsDir
}

func resolveTargets(cfg Config) ([]ServerTarget, []error) {
	var targets []ServerTarget
	var errs []error
	seenDirs := make(map[string]bool)
	seenIDs := make(map[string]int)

	register := func(c ServerTarget, discovered bool) {
		stripped := false
		if discovered {
			if c.ModsDir != "" && seenDirs[canonicalPathKey(c.ModsDir)] {
				c.ModsDir = ""
				stripped = true
			}
			if c.PluginsDir != "" && seenDirs[canonicalPathKey(c.PluginsDir)] {
				c.PluginsDir = ""
				stripped = true
			}
			if c.ModsDir == "" && c.PluginsDir == "" {
				return
			}
		}
		if idx, dup := seenIDs[c.ServerID]; dup {
			existing := &targets[idx]
			if discovered && stripped &&
				(c.ModsDir == "" || existing.ModsDir == "") &&
				(c.PluginsDir == "" || existing.PluginsDir == "") {
				if c.ModsDir != "" {
					existing.ModsDir = c.ModsDir
					seenDirs[canonicalPathKey(c.ModsDir)] = true
				}
				if c.PluginsDir != "" {
					existing.PluginsDir = c.PluginsDir
					seenDirs[canonicalPathKey(c.PluginsDir)] = true
				}
				return
			}
			errs = append(errs, fmt.Errorf("duplicate serverId %q (%q and %q)", c.ServerID, primaryDir(existing.ModsDir, existing.PluginsDir), primaryDir(c.ModsDir, c.PluginsDir)))
			return
		}
		if c.ModsDir != "" {
			seenDirs[canonicalPathKey(c.ModsDir)] = true
		}
		if c.PluginsDir != "" {
			seenDirs[canonicalPathKey(c.PluginsDir)] = true
		}
		seenIDs[c.ServerID] = len(targets)
		targets = append(targets, c)
	}

	for _, t := range cfg.Servers {
		serverID := strings.TrimSpace(t.ServerID)
		modsDir := strings.TrimSpace(t.ModsDir)
		pluginsDir := strings.TrimSpace(t.PluginsDir)
		if serverID == "" || (modsDir == "" && pluginsDir == "") {
			errs = append(errs, fmt.Errorf("invalid server entry (serverId=%q, modsDir=%q, pluginsDir=%q)", t.ServerID, t.ModsDir, t.PluginsDir))
			continue
		}
		register(ServerTarget{ServerID: serverID, ModsDir: modsDir, PluginsDir: pluginsDir}, false)
	}

	for _, rawRoot := range cfg.ScanDirs {
		root := strings.TrimSpace(rawRoot)
		if root == "" {
			continue
		}
		info, err := os.Stat(root)
		if err != nil {
			errs = append(errs, fmt.Errorf("scan dir %q: %w", root, err))
			continue
		}
		if !info.IsDir() {
			errs = append(errs, fmt.Errorf("scan dir %q is not a directory", root))
			continue
		}

		rootLabelPath := root
		if abs, err := filepath.Abs(root); err == nil {
			rootLabelPath = abs
		}
		if direct := discoverDirTargets(filepath.Base(filepath.Clean(rootLabelPath)), root); len(direct) > 0 {
			for _, c := range direct {
				register(c, true)
			}
			continue
		}

		entries, err := os.ReadDir(root)
		if err != nil {
			errs = append(errs, fmt.Errorf("read scan dir %q: %w", root, err))
			continue
		}
		for _, entry := range entries {
			childDir := filepath.Join(root, entry.Name())
			isDir := entry.IsDir()
			if !isDir && entry.Type()&os.ModeSymlink != 0 {
				isDir = isExistingDir(childDir)
			}
			if !isDir {
				continue
			}
			for _, c := range discoverDirTargets(entry.Name(), childDir) {
				register(c, true)
			}
		}
	}

	return targets, errs
}

var partialRetryDelay = 500 * time.Millisecond

func postWithChunkLoop(client *http.Client, endpoint, token string, reqBody RawInventoryRequest, maxBatches int) error {
	payload, err := json.Marshal(reqBody)
	if err != nil {
		return err
	}

	prevRemaining := -1
	for attempt := 1; maxBatches <= 0 || attempt <= maxBatches; attempt++ {
		req, err := http.NewRequest(http.MethodPost, endpoint, bytes.NewReader(payload))
		if err != nil {
			return err
		}
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("Authorization", "Bearer "+token)

		resp, err := client.Do(req)
		if err != nil {
			return err
		}
		rawResp, err := io.ReadAll(resp.Body)
		resp.Body.Close()
		if err != nil {
			return err
		}
		if resp.StatusCode >= 400 {
			return fmt.Errorf("sync HTTP %d: %s", resp.StatusCode, string(rawResp))
		}

		var out SyncResponse
		if err := json.Unmarshal(rawResp, &out); err != nil {
			return err
		}
		if out.Status != "partial" {
			fmt.Printf("[%s] status=%s mods=%d\n", reqBody.ServerID, out.Status, len(reqBody.Mods))
			return nil
		}
		if out.Remaining <= 0 {
			return fmt.Errorf("[%s] partial sync returned non-positive remaining=%d", reqBody.ServerID, out.Remaining)
		}
		if prevRemaining >= 0 && out.Remaining >= prevRemaining {
			return fmt.Errorf("[%s] partial sync stalled at remaining=%d (previous=%d)", reqBody.ServerID, out.Remaining, prevRemaining)
		}
		prevRemaining = out.Remaining
		fmt.Printf("[%s] partial batch %d complete, remaining=%d\n", reqBody.ServerID, attempt, out.Remaining)
		if maxBatches > 0 && attempt >= maxBatches {
			break
		}
		if partialRetryDelay > 0 {
			time.Sleep(partialRetryDelay)
		}
	}
	return fmt.Errorf("[%s] exceeded max partial sync iterations (%d)", reqBody.ServerID, maxBatches)
}

func main() {
	cfgPath := flag.String("config", "exporter.json", "Path to exporter config JSON")
	flag.Parse()

	cfgRaw, err := os.ReadFile(*cfgPath)
	if err != nil {
		fmt.Fprintf(os.Stderr, "read config: %v\n", err)
		os.Exit(1)
	}
	var cfg Config
	if err := json.Unmarshal(cfgRaw, &cfg); err != nil {
		fmt.Fprintf(os.Stderr, "parse config: %v\n", err)
		os.Exit(1)
	}

	token := cfg.Token
	if cfg.TokenEnv != "" {
		if envVal := os.Getenv(cfg.TokenEnv); envVal != "" {
			token = envVal
		}
	}
	if token == "" {
		fmt.Fprintln(os.Stderr, "missing sync token")
		os.Exit(1)
	}

	if len(cfg.ScanDirs) == 0 && len(cfg.Servers) == 0 {
		fmt.Fprintln(os.Stderr, "no servers or scanDirs configured")
		os.Exit(1)
	}

	targets, discoverErrs := resolveTargets(cfg)

	cache := make(map[string]LocalCacheEntry)
	if cfg.CachePath != "" {
		if raw, err := os.ReadFile(cfg.CachePath); err == nil {
			_ = json.Unmarshal(raw, &cache)
		}
	}

	failed := 0
	for _, err := range discoverErrs {
		fmt.Fprintf(os.Stderr, "discovery failed: %v\n", err)
		failed++
	}

	client := &http.Client{Timeout: 30 * time.Second}
	for _, target := range targets {
		inv, err := scanServer(target, cache)
		if err != nil {
			fmt.Fprintf(os.Stderr, "[%s] scan failed: %v\n", target.ServerID, err)
			failed++
			continue
		}
		if err := postWithChunkLoop(client, cfg.Endpoint, token, inv, cfg.MaxPartialBatches); err != nil {
			fmt.Fprintf(os.Stderr, "[%s] upload failed: %v\n", target.ServerID, err)
			failed++
		}
	}

	if cfg.CachePath != "" {
		if err := os.MkdirAll(filepath.Dir(cfg.CachePath), 0o755); err != nil {
			fmt.Fprintf(os.Stderr, "create cache dir: %v\n", err)
		} else if out, err := json.MarshalIndent(cache, "", "  "); err != nil {
			fmt.Fprintf(os.Stderr, "marshal cache: %v\n", err)
		} else if err := os.WriteFile(cfg.CachePath, out, 0o600); err != nil {
			fmt.Fprintf(os.Stderr, "write cache: %v\n", err)
		}
	}

	if failed > 0 {
		fmt.Fprintf(os.Stderr, "exporter finished with %d error(s)\n", failed)
		os.Exit(1)
	}
}
