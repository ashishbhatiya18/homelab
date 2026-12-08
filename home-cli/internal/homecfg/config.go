// Package homecfg loads ~/.config/home/config.yaml: the nodes and stacks
// `home` manages. Created by `home setup`; holds no secrets.
package homecfg

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"gopkg.in/yaml.v3"
)

func DefaultPath() string {
	if p := os.Getenv("HOME_CONFIG"); p != "" {
		return p
	}
	h, _ := os.UserHomeDir()
	return filepath.Join(h, ".config", "home", "config.yaml")
}

func StateDir() string {
	h, _ := os.UserHomeDir()
	return filepath.Join(h, ".local", "state", "home")
}

type Config struct {
	Nodes   []Node  `yaml:"nodes"`
	Upgrade Upgrade `yaml:"upgrade"`
	Checks  Checks  `yaml:"checks"`
	// Hooks run before a stack update, keyed by "node/stack". Each entry is a
	// `home` command line, e.g. "br backup myapp".
	Hooks map[string][]string `yaml:"pre_update_hooks,omitempty"`
	// Cloudflare is set by `home cloud setup`; the API token is in the Keychain.
	Cloudflare *Cloudflare `yaml:"cloudflare,omitempty"`
	// Auth locates the Authelia instance `home auth` manages.
	Auth *Auth `yaml:"auth,omitempty"`
	// Immich enables the daily video job (`home immich`); nil disables it.
	Immich *Immich `yaml:"immich,omitempty"`
}

// Auth is where Authelia runs. Only Node is required; the rest default to the
// layout of a node's stacks_dir (…/secrets/network/authelia, …/data/authelia).
// Immich locates an Immich server whose videos `home immich compress`
// re-encodes in place. Defaults follow Immich's own docker-compose.yml.
type Immich struct {
	// DBNode runs the Postgres container (DBContainer, DBUser, DBName).
	DBNode      string `yaml:"db_node"`
	DBContainer string `yaml:"db_container,omitempty"` // immich_postgres
	DBUser      string `yaml:"db_user,omitempty"`      // postgres
	DBName      string `yaml:"db_name,omitempty"`      // immich
	// FilesNode holds FilesDir, the host directory Immich mounts as /data.
	FilesNode string `yaml:"files_node,omitempty"` // db_node
	FilesDir  string `yaml:"files_dir"`
	// Replaced originals wait in OriginalsDir (same filesystem as FilesDir)
	// for KeepDays before they are deleted; 0 deletes them at once.
	OriginalsDir string `yaml:"originals_dir,omitempty"` // <files_dir>/../immich-originals
	KeepDays     *int   `yaml:"keep_days,omitempty"`     // 7
	RunAt        string `yaml:"run_at,omitempty"`        // 02:00, daily queue reminder (catches up after sleep)
	CRF          int    `yaml:"crf,omitempty"`           // 26
	Preset       string `yaml:"preset,omitempty"`        // medium
	// Videos under MinMbps, or whose re-encode saves less than MinSaving,
	// are left alone; the run stops while FilesDir has under MinFreeGB free.
	MinMbps   float64 `yaml:"min_mbps,omitempty"`    // 4
	MinSaving float64 `yaml:"min_saving,omitempty"`  // 0.3
	MinFreeGB int     `yaml:"min_free_gb,omitempty"` // 20
}

// Resolved fills in the defaults.
func (m Immich) Resolved() Immich {
	str := func(v *string, d string) {
		if *v == "" {
			*v = d
		}
	}
	str(&m.DBContainer, "immich_postgres")
	str(&m.DBUser, "postgres")
	str(&m.DBName, "immich")
	str(&m.FilesNode, m.DBNode)
	m.FilesDir = strings.TrimSuffix(m.FilesDir, "/")
	str(&m.OriginalsDir, filepath.Dir(m.FilesDir)+"/immich-originals")
	str(&m.RunAt, "02:00")
	str(&m.Preset, "medium")
	if m.KeepDays == nil {
		d := 7
		m.KeepDays = &d
	}
	if m.CRF == 0 {
		m.CRF = 26
	}
	if m.MinMbps == 0 {
		m.MinMbps = 4
	}
	if m.MinSaving == 0 {
		m.MinSaving = 0.3
	}
	if m.MinFreeGB == 0 {
		m.MinFreeGB = 20
	}
	return m
}

type Auth struct {
	Node string `yaml:"node"`
	// Stack and Service hold the Authelia container (restarted to apply
	// client changes); Container is its name for docker exec.
	Stack     string `yaml:"stack,omitempty"`
	Service   string `yaml:"service,omitempty"`
	Container string `yaml:"container,omitempty"`
	// Dir is the node directory with users.yml, clients.yml and the client
	// secret digests; Mount is where the container sees it.
	Dir   string `yaml:"dir,omitempty"`
	Mount string `yaml:"mount,omitempty"`
	// Data holds notification.txt (the filesystem notifier).
	Data string `yaml:"data,omitempty"`
	// URL is the issuer, shown when a client is added.
	URL string `yaml:"url,omitempty"`
}

// Resolved fills the defaults for n, the node Authelia runs on.
func (a Auth) Resolved(n *Node) Auth {
	base := strings.TrimSuffix(filepath.Dir(n.StacksDir), "/")
	def := func(v *string, d string) {
		if *v == "" {
			*v = d
		}
	}
	def(&a.Stack, "network")
	def(&a.Container, "authelia")
	def(&a.Service, a.Container)
	def(&a.Dir, base+"/secrets/network/authelia")
	def(&a.Data, base+"/data/authelia")
	def(&a.Mount, "/secrets")
	return a
}

type Cloudflare struct {
	AccountID string `yaml:"account_id"`
	// Dir holds tunnels/*.yaml and zones/*.yaml, typically in the repo with
	// the stacks; a leading ~/ is the home directory.
	Dir string `yaml:"dir"`
}

// CloudDir is Dir with ~/ expanded.
func (c *Cloudflare) CloudDir() string {
	if rest, ok := strings.CutPrefix(c.Dir, "~/"); ok {
		h, _ := os.UserHomeDir()
		return filepath.Join(h, rest)
	}
	return c.Dir
}

type Node struct {
	Name string `yaml:"name"`
	SSH  string `yaml:"ssh"`
	// Tailscale is a second ssh target (e.g. user@100.x.y.z), used when SSH
	// doesn't answer — off the LAN.
	Tailscale string `yaml:"tailscale,omitempty"`
	// StacksDir holds one directory per stack, each with a compose file.
	StacksDir string `yaml:"stacks_dir"`
	// Bundle is the image `home deploy` rolls out to this node (e.g.
	// ghcr.io/me/node-ab): a FROM-scratch image holding /stacks, deployed to
	// StacksDir; releases are kept next to it. Empty: no bundle deploys.
	Bundle string `yaml:"bundle,omitempty"`
}

type Upgrade struct {
	// Order nodes are upgraded/rebooted in; put nodes that host shared
	// services (databases, proxies) last.
	Order []string `yaml:"order,flow"`
	// RebootIfRequired reboots a node at the end of `home upgrade` when the
	// OS asks for it.
	RebootIfRequired *bool `yaml:"reboot_if_required,omitempty"`
}

func (u Upgrade) Reboot() bool { return u.RebootIfRequired == nil || *u.RebootIfRequired }

type Checks struct {
	DailyAt         string `yaml:"daily_at"`
	DiskWarnPercent int    `yaml:"disk_warn_percent"`
	// NotifyWhenClear also notifies when nothing needs attention.
	NotifyWhenClear *bool `yaml:"notify_when_clear,omitempty"`
}

func (c Checks) WhenClear() bool { return c.NotifyWhenClear == nil || *c.NotifyWhenClear }

// DueSince returns the most recent scheduled check time at or before now.
func (c Checks) DueSince(now time.Time) time.Time {
	h, m := 9, 0
	fmt.Sscanf(c.DailyAt, "%d:%d", &h, &m)
	t := time.Date(now.Year(), now.Month(), now.Day(), h, m, 0, 0, now.Location())
	if t.After(now) {
		t = t.AddDate(0, 0, -1)
	}
	return t
}

func Load(path string) (*Config, error) {
	b, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, fmt.Errorf("no config at %s — run `home setup`", path)
		}
		return nil, err
	}
	var c Config
	if err := yaml.Unmarshal(b, &c); err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	if c.Checks.DailyAt == "" {
		c.Checks.DailyAt = "09:00"
	}
	if c.Checks.DiskWarnPercent == 0 {
		c.Checks.DiskWarnPercent = 80
	}
	if len(c.Nodes) == 0 {
		return nil, errors.New("no nodes configured — run `home setup`")
	}
	seen := map[string]bool{}
	for _, n := range c.Nodes {
		if n.Name == "" || n.SSH == "" || n.StacksDir == "" {
			return nil, fmt.Errorf("node %q needs name, ssh and stacks_dir", n.Name)
		}
		if seen[n.Name] {
			return nil, fmt.Errorf("duplicate node %q", n.Name)
		}
		seen[n.Name] = true
	}
	for _, o := range c.Upgrade.Order {
		if !seen[o] {
			return nil, fmt.Errorf("upgrade.order names unknown node %q", o)
		}
	}
	if m := c.Immich; m != nil {
		if !seen[m.DBNode] || (m.FilesNode != "" && !seen[m.FilesNode]) {
			return nil, errors.New("immich: db_node and files_node must name configured nodes")
		}
		if !strings.HasPrefix(m.FilesDir, "/") || m.FilesDir == "/" {
			return nil, errors.New("immich: files_dir must be the absolute host directory Immich mounts as /data")
		}
	}
	if c.Auth != nil && !seen[c.Auth.Node] {
		return nil, fmt.Errorf("auth.node names unknown node %q", c.Auth.Node)
	}
	return &c, nil
}

// Node returns the named node.
func (c *Config) Node(name string) (*Node, error) {
	for i := range c.Nodes {
		if c.Nodes[i].Name == name {
			return &c.Nodes[i], nil
		}
	}
	return nil, fmt.Errorf("unknown node %q", name)
}

// Ordered returns nodes in upgrade order (unlisted nodes first, in config order).
func (c *Config) Ordered(only string) ([]Node, error) {
	if only != "" && only != "all" {
		n, err := c.Node(only)
		if err != nil {
			return nil, err
		}
		return []Node{*n}, nil
	}
	pos := map[string]int{}
	for i, n := range c.Upgrade.Order {
		pos[n] = i + 1
	}
	var first, rest []Node
	for _, n := range c.Nodes {
		if pos[n.Name] == 0 {
			first = append(first, n)
		}
	}
	for _, name := range c.Upgrade.Order {
		n, _ := c.Node(name)
		rest = append(rest, *n)
	}
	return append(first, rest...), nil
}

// Hosts maps node names to SSH targets for remote.Runner.
func (c *Config) Hosts() map[string]string {
	m := map[string]string{}
	for _, n := range c.Nodes {
		m[n.Name] = n.SSH
	}
	return m
}

// Fallbacks maps node names to their Tailscale targets, for remote.Runner.
func (c *Config) Fallbacks() map[string]string {
	m := map[string]string{}
	for _, n := range c.Nodes {
		if n.Tailscale != "" {
			m[n.Name] = n.Tailscale
		}
	}
	return m
}

const header = "# home configuration — created by `home setup`. No secrets here.\n" +
	"# Backups (home br) are configured separately in br.yaml.\n\n"

func Save(path string, c *Config) error {
	var buf bytes.Buffer
	buf.WriteString(header)
	enc := yaml.NewEncoder(&buf)
	enc.SetIndent(2)
	if err := enc.Encode(c); err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return err
	}
	if old, err := os.ReadFile(path); err == nil {
		os.WriteFile(path+".prev", old, 0o600)
	}
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, buf.Bytes(), 0o600); err != nil {
		return err
	}
	if err := os.Rename(tmp, path); err != nil {
		return err
	}
	_, err := Load(path)
	return err
}
