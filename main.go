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
	"sort"
	"strings"
	"time"

	"github.com/pelletier/go-toml/v2"
)

type ServerTarget struct {
	ServerID string `json:"serverId"`
	ModsDir  string `json:"modsDir"`
}

type Config struct {
	Endpoint  string         `json:"endpoint"`
	TokenEnv  string         `json:"tokenEnv"`
	Token     string         `json:"token,omitempty"`
	CachePath string         `json:"cachePath"`
	Servers   []ServerTarget `json:"servers"`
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
	entries, err := os.ReadDir(target.ModsDir)
	if err != nil {
		return RawInventoryRequest{}, err
	}

	mods := make([]RawModFile, 0, len(entries))
	for _, entry := range entries {
		if entry.IsDir() || !strings.EqualFold(filepath.Ext(entry.Name()), ".jar") {
			// Skip directories and non-.jar files (e.g. shaderpack .zip) silently.
			continue
		}
		absPath := filepath.Join(target.ModsDir, entry.Name())
		info, err := entry.Info()
		if err != nil {
			return RawInventoryRequest{}, err
		}
		mtime := info.ModTime().UnixNano()
		if cached, ok := cache[absPath]; ok && cached.SizeBytes == info.Size() && cached.MtimeUnix == mtime {
			mods = append(mods, RawModFile{
				Filename:  entry.Name(),
				SizeBytes: cached.SizeBytes,
				SHA512:    cached.SHA512,
				Murmur2:   cached.Murmur2,
				JarMeta:   cached.JarMeta,
			})
			continue
		}

		data, err := os.ReadFile(absPath)
		if err != nil {
			return RawInventoryRequest{}, err
		}
		sum := sha512.Sum512(data)
		shaHex := hex.EncodeToString(sum[:])
		mm2 := murmur2CurseForge(data)
		meta := extractJarMeta(absPath)

		cache[absPath] = LocalCacheEntry{
			SizeBytes: info.Size(),
			MtimeUnix: mtime,
			SHA512:    shaHex,
			Murmur2:   mm2,
			JarMeta:   meta,
		}
		mods = append(mods, RawModFile{
			Filename:  entry.Name(),
			SizeBytes: info.Size(),
			SHA512:    shaHex,
			Murmur2:   mm2,
			JarMeta:   meta,
		})
	}

	sort.Slice(mods, func(i, j int) bool {
		return mods[i].Filename < mods[j].Filename
	})

	h := sha256.New()
	for _, m := range mods {
		fmt.Fprintf(h, "%s:%s\n", m.Filename, m.SHA512)
	}
	invHash := hex.EncodeToString(h.Sum(nil))

	return RawInventoryRequest{
		ServerID:      target.ServerID,
		InventoryHash: invHash,
		ScannedAt:     time.Now().UTC().Format(time.RFC3339),
		Mods:          mods,
	}, nil
}

func postWithChunkLoop(client *http.Client, endpoint, token string, reqBody RawInventoryRequest) error {
	payload, err := json.Marshal(reqBody)
	if err != nil {
		return err
	}

	for attempt := 1; attempt <= 10; attempt++ {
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
		fmt.Printf("[%s] partial batch complete, remaining=%d\n", reqBody.ServerID, out.Remaining)
		time.Sleep(500 * time.Millisecond)
	}
	return fmt.Errorf("[%s] exceeded max partial sync iterations", reqBody.ServerID)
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

	cache := make(map[string]LocalCacheEntry)
	if cfg.CachePath != "" {
		if raw, err := os.ReadFile(cfg.CachePath); err == nil {
			_ = json.Unmarshal(raw, &cache)
		}
	}

	client := &http.Client{Timeout: 30 * time.Second}
	for _, target := range cfg.Servers {
		inv, err := scanServer(target, cache)
		if err != nil {
			fmt.Fprintf(os.Stderr, "[%s] scan failed: %v\n", target.ServerID, err)
			continue
		}
		if err := postWithChunkLoop(client, cfg.Endpoint, token, inv); err != nil {
			fmt.Fprintf(os.Stderr, "[%s] upload failed: %v\n", target.ServerID, err)
		}
	}

	if cfg.CachePath != "" {
		if out, err := json.MarshalIndent(cache, "", "  "); err == nil {
			_ = os.WriteFile(cfg.CachePath, out, 0o600)
		}
	}
}
