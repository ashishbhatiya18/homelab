// Package deploy rolls node bundles out to nodes over SSH — no agent and no
// git checkout on the node.
//
// A bundle is a FROM-scratch image (built by CI) holding /stacks: the node's
// stacks plus node.sh and node.conf. On the node, with stacks_dir =
// <base>/stacks:
//
//	<base>/releases/<digest>/stacks/  each bundle, extracted (the newest few are kept)
//	<base>/stacks/                    the deployed files compose runs from
//	<base>/stacks/.release            what is deployed: revision, digest, previous
//
// Deploying syncs the new release into stacks_dir (changed files are
// rewritten in place, so single-file bind mounts see them; files the release
// dropped are deleted; files that never came from a release are left alone),
// then starts the changed stacks with node.sh phase by phase (stacks in the
// node's ORDER one at a time, then all others together), waiting until every
// stack of a phase is healthy before the next. If one is not, the previous release is
// synced back and the stacks started so far are started again from it.
package deploy

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"path"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/ashishbhatiya18/home/internal/homecfg"
	"github.com/ashishbhatiya18/home/internal/registry"
	"github.com/ashishbhatiya18/home/internal/remote"
	"github.com/ashishbhatiya18/home/internal/stack"
)

// Keep is how many extracted releases stay on a node (the deployed and the
// previous one are always kept).
const Keep = 5

type Deployer struct {
	R     *remote.Runner
	SM    *stack.Manager
	Creds func(host string) *registry.Cred
	Logf  func(string, ...any)
	// Hook returns the pre-update hook for a stack ("node/stack"), or nil. It
	// runs before that stack is started from the new release.
	Hook func(id string) func() error
	// Out receives node.sh/compose output.
	Out io.Writer
}

// Release is what a node has deployed (from its .release file).
type Release struct {
	Revision, Digest, Image, Previous, DeployedAt string
}

// Short is the revision's first 12 characters, or "none".
func (r Release) Short() string {
	if r.Revision == "" {
		return "none"
	}
	if len(r.Revision) > 12 {
		return r.Revision[:12]
	}
	return r.Revision
}

type paths struct{ live, releases, secrets string }

func pathsOf(n homecfg.Node) paths {
	live := strings.TrimRight(n.StacksDir, "/")
	base := path.Dir(live)
	return paths{live: live, releases: path.Join(base, "releases"), secrets: path.Join(base, "secrets")}
}

// SecretsDir is where node n keeps its secrets: next to stacks_dir.
func SecretsDir(n homecfg.Node) string { return pathsOf(n).secrets }

// ContentDir is where the stacks of the release with digest are on node n
// once Prepare extracted it.
func ContentDir(n homecfg.Node, digest string) string { return pathsOf(n).content(digest) }

// ErrMissingSecrets is returned by Apply for a release whose stacks reference
// secret files that don't exist on the node.
var ErrMissingSecrets = errors.New("secret files missing on the node")

func (p paths) releaseDir(digest string) string {
	return p.releases + "/" + strings.TrimPrefix(digest, "sha256:")
}

// content is where a release's stacks are, inside its release dir.
func (p paths) content(digest string) string { return p.releaseDir(digest) + "/stacks" }

func repoOf(bundle string) string {
	if i := strings.LastIndex(bundle, ":"); i > strings.LastIndex(bundle, "/") {
		return bundle[:i]
	}
	return bundle
}

// Current reads the node's .release (zero Release if nothing is deployed).
func (d *Deployer) Current(ctx context.Context, n homecfg.Node) (Release, error) {
	out, err := d.R.Output(ctx, n.Name, "cat "+remote.Quote(pathsOf(n).live+"/.release")+" 2>/dev/null || true")
	if err != nil {
		return Release{}, err
	}
	return parseRelease(out), nil
}

func parseRelease(s string) Release {
	var r Release
	for _, l := range strings.Split(s, "\n") {
		k, v, _ := strings.Cut(strings.TrimSpace(l), "=")
		switch k {
		case "revision":
			r.Revision = v
		case "digest":
			r.Digest = v
		case "image":
			r.Image = v
		case "previous":
			r.Previous = v
		case "deployed_at":
			r.DeployedAt = v
		}
	}
	return r
}

// Latest asks the registry for the digest of the node's bundle at tag.
func (d *Deployer) Latest(ctx context.Context, n homecfg.Node, tag string) (string, error) {
	if n.Bundle == "" {
		return "", fmt.Errorf("%s has no bundle configured", n.Name)
	}
	ref, err := registry.Parse(repoOf(n.Bundle) + ":" + tag)
	if err != nil {
		return "", err
	}
	var cred *registry.Cred
	if d.Creds != nil {
		cred = d.Creds(ref.Registry)
	}
	return registry.Digest(ctx, ref, cred)
}

// Plan is what deploying one release to one node would change.
type Plan struct {
	Node    homecfg.Node
	From    Release  // deployed now (zero on a first deploy)
	To      Release  // Revision, Digest, Image of the new release
	Changed []string // stacks to start, in the node's start order
	// ChangedFiles: per changed stack, its files (relative paths) that are new
	// or differ; services bind-mounting one are restarted after the start.
	ChangedFiles map[string][]string
	Phases       [][]string // Changed grouped into start phases (from node.sh phases)
	Removed      []string   // stacks gone from the release; stopped and removed (node.sh down)
	Files        []string   // node-level files that change (node.sh, node.conf)
	// Recreate starts every stack with fresh containers (node.sh recreate),
	// not only the changed ones.
	Recreate bool
	// MissingSecrets are the secret files ("stack path") that stacks to be
	// started reference in their new compose.yaml but the node doesn't have;
	// Apply refuses such a plan. Migrations are the stacks among them that
	// ship a secrets.migrate.yaml (`home secret migrate` creates the files).
	MissingSecrets []string
	Migrations     map[string]bool
}

func (p *Plan) Empty() bool { return len(p.Changed)+len(p.Removed)+len(p.Files) == 0 }

const prepareScript = `set -euo pipefail
ref=%[1]s rel=%[2]s dir=%[3]s live=%[4]s sec=%[5]s
mkdir -p "$rel"
if [ ! -d "$dir" ]; then
  docker pull -q "$ref" >/dev/null
  tmp="$dir.tmp"; rm -rf "$tmp"; mkdir -p "$tmp"
  cid=$(docker create "$ref" none)
  trap 'docker rm -f "$cid" >/dev/null 2>&1 || true' EXIT
  docker export "$cid" | tar -x -C "$tmp" stacks
  docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$ref" > "$tmp/REVISION"
  mv "$tmp" "$dir"
fi
new="$dir/stacks"
[ -d "$new" ] || { echo "the bundle has no /stacks" >&2; exit 1; }
echo "revision=$(cat "$dir/REVISION")"
for d in "$new"/*/; do
  s=$(basename "$d"); [ -f "$d/compose.yaml" ] || continue
  # Changed: new, or any difference other than files only present on the node.
  if [ ! -d "$live/$s" ] || { diff -rq "$live/$s" "$d" 2>/dev/null || true; } | grep -qv "^Only in $live/$s"; then
    echo "changed=$s"
    # Its files that are new or differ: services that bind-mount one are
    # restarted, since compose up only recreates on compose changes.
    if [ -d "$live/$s" ]; then
      (cd "$d" && find . -type f) | while IFS= read -r f; do
        cmp -s "$d/$f" "$live/$s/$f" || echo "cfile=$s ${f#./}"
      done
    fi
  fi
done
for d in "$live"/*/; do
  [ -f "$d/compose.yaml" ] || continue
  s=$(basename "$d"); [ -d "$new/$s" ] || echo "removed=$s"
done
for f in node.sh node.conf; do cmp -s "$new/$f" "$live/$f" || echo "file=$f"; done
# Secret files each stack's compose.yaml references (absolute paths under
# $sec, comments left out) that the node doesn't have.
secre=$(printf '%%s' "$sec" | sed 's/[].[\*^$]/\\&/g')
for d in "$new"/*/; do
  s=$(basename "$d"); [ -f "$d/compose.yaml" ] || continue
  [ -f "$d/secrets.migrate.yaml" ] && echo "migrate=$s"
  refs=$(grep -v '^[[:space:]]*#' "$d/compose.yaml" | sed 's/[[:space:]]#.*//' | grep -oE "$secre/[^]\"' :,}]+" | sort -u || true)
  for p in $refs; do
    [ -e "$p" ] || sudo -n test -e "$p" 2>/dev/null || echo "missing=$s $p"
  done
done
bash "$new/node.sh" phases | sed 's/^/phase=/'
`

// Prepare pulls the release (by digest) on the node, extracts it next to the
// others and works out what deploying it changes. Nothing deployed changes.
func (d *Deployer) Prepare(ctx context.Context, n homecfg.Node, digest string, recreate bool) (*Plan, error) {
	from, err := d.Current(ctx, n)
	if err != nil {
		return nil, err
	}
	p := pathsOf(n)
	ref := repoOf(n.Bundle) + "@" + digest
	script := fmt.Sprintf(prepareScript, remote.Quote(ref), remote.Quote(p.releases), remote.Quote(p.releaseDir(digest)), remote.Quote(p.live), remote.Quote(p.secrets))
	out, err := d.R.Output(ctx, n.Name, "bash -s <<'HOME_EOF'\n"+script+"HOME_EOF")
	if err != nil {
		return nil, fmt.Errorf("preparing release on %s: %w", n.Name, err)
	}
	plan := &Plan{Node: n, From: from, To: Release{Digest: digest, Image: n.Bundle}, Recreate: recreate, ChangedFiles: map[string][]string{}}
	changed := map[string]bool{}
	var phases [][]string
	var missing []string
	migrations := map[string]bool{}
	sc := bufio.NewScanner(strings.NewReader(out))
	for sc.Scan() {
		k, v, _ := strings.Cut(sc.Text(), "=")
		switch k {
		case "revision":
			plan.To.Revision = v
		case "changed":
			changed[v] = true
		case "cfile":
			if st, f, ok := strings.Cut(v, " "); ok {
				plan.ChangedFiles[st] = append(plan.ChangedFiles[st], f)
			}
		case "removed":
			plan.Removed = append(plan.Removed, v)
		case "file":
			plan.Files = append(plan.Files, v)
		case "phase":
			phases = append(phases, strings.Fields(v))
		case "missing":
			missing = append(missing, v)
		case "migrate":
			migrations[v] = true
		}
	}
	for _, ph := range phases {
		var keep []string
		for _, s := range ph {
			if changed[s] || recreate {
				keep = append(keep, s)
			}
		}
		if len(keep) > 0 {
			plan.Phases = append(plan.Phases, keep)
			plan.Changed = append(plan.Changed, keep...)
		}
	}
	plan.MissingSecrets, plan.Migrations = missingFor(plan.Changed, missing, migrations)
	return plan, nil
}

// missingFor keeps the missing secrets ("stack path") and migrations of the
// stacks that are going to be started.
func missingFor(started, missing []string, migrations map[string]bool) ([]string, map[string]bool) {
	start := map[string]bool{}
	for _, s := range started {
		start[s] = true
	}
	var out []string
	mig := map[string]bool{}
	for _, m := range missing {
		s, _, _ := strings.Cut(m, " ")
		if start[s] {
			out = append(out, m)
			if migrations[s] {
				mig[s] = true
			}
		}
	}
	return out, mig
}

// MissingError explains a plan's missing secret files, or is nil.
func (p *Plan) MissingError() error {
	if len(p.MissingSecrets) == 0 {
		return nil
	}
	var b strings.Builder
	for _, m := range p.MissingSecrets {
		s, f, _ := strings.Cut(m, " ")
		fmt.Fprintf(&b, "\n  %s: %s", s, f)
	}
	var mig []string
	other := false
	for _, m := range p.MissingSecrets {
		s, _, _ := strings.Cut(m, " ")
		if !p.Migrations[s] {
			other = true
		}
	}
	for s := range p.Migrations {
		mig = append(mig, p.Node.Name+"/"+s)
	}
	sort.Strings(mig)
	hint := "create them on the node first"
	if len(mig) > 0 {
		hint = "run `home secret migrate " + strings.Join(mig, "`, `home secret migrate ") + "`"
		if other {
			hint += ", and create the others"
		}
	}
	return fmt.Errorf("%s: %w:%s\n%s", p.Node.Name, ErrMissingSecrets, b.String(), hint)
}

const syncScript = `set -euo pipefail
new=%[1]s old=%[2]s live=%[3]s
mkdir -p "$live"
rsync -a --checksum --inplace "$new/" "$live/"
if [ -n "$old" ] && [ -d "$old" ]; then
  comm -23 <(cd "$old" && find . -type f | sort) <(cd "$new" && find . -type f | sort) |
    while IFS= read -r f; do rm -f "$live/$f"; echo "removed ${f#./}"; done
  # Folders left empty, e.g. a removed stack's (node.sh down needs only its name).
  find "$live" -mindepth 1 -type d -empty -delete
fi
`

// sync makes the live dir match release `to`; `from` (may be "") is the
// release being replaced, whose files the new one dropped get deleted.
func (d *Deployer) sync(ctx context.Context, n homecfg.Node, to, from Release) error {
	p := pathsOf(n)
	old := ""
	if from.Digest != "" {
		old = p.content(from.Digest)
	}
	script := fmt.Sprintf(syncScript, remote.Quote(p.content(to.Digest)), remote.Quote(old), remote.Quote(p.live))
	if err := d.R.Run(ctx, n.Name, "bash -s <<'HOME_EOF'\n"+script+"HOME_EOF", nil, d.Out); err != nil {
		return err
	}
	rec := fmt.Sprintf("revision=%s\ndigest=%s\nimage=%s\nprevious=%s\ndeployed_at=%s\n",
		to.Revision, to.Digest, to.Image, to.Previous, time.Now().Format(time.RFC3339))
	f := remote.Quote(p.live + "/.release")
	return d.R.Run(ctx, n.Name, "cat > "+f+".tmp && mv "+f+".tmp "+f, strings.NewReader(rec), nil)
}

// start starts one phase's stacks with a single node.sh call (which runs
// them in parallel), restarts the services whose mounted files changed and
// waits until all of them are healthy.
func (d *Deployer) start(ctx context.Context, n homecfg.Node, names []string, recreate bool, files map[string][]string) error {
	dir := pathsOf(n).live
	if err := d.SM.StartMany(ctx, n.Name, dir, names, recreate, d.Out); err != nil {
		return err
	}
	if !recreate { // recreate already gave every container a fresh start
		for _, name := range names {
			if err := d.restartMounting(ctx, n, dir, name, files[name]); err != nil {
				return fmt.Errorf("%s: %w", name, err)
			}
		}
	}
	errs := make([]error, len(names))
	var wg sync.WaitGroup
	for i, name := range names {
		wg.Add(1)
		go func(i int, name string) {
			defer wg.Done()
			if err := d.SM.WaitHealthy(ctx, stack.Stack{Node: n.Name, Name: name, Dir: dir}); err != nil {
				errs[i] = fmt.Errorf("%s: %w", name, err)
			}
		}(i, name)
	}
	wg.Wait()
	return errors.Join(errs...)
}

// Apply deploys a prepared plan. On a stack that does not come up healthy it
// rolls the node back to the previous release and returns the error.
func (d *Deployer) Apply(ctx context.Context, p *Plan) error {
	if err := p.MissingError(); err != nil {
		return err
	}
	n := p.Node
	to := p.To
	to.Previous = p.From.Digest
	d.Logf("%s: deploying %s (was %s)", n.Name, to.Short(), p.From.Short())
	if err := d.sync(ctx, n, to, p.From); err != nil {
		return fmt.Errorf("syncing release: %w", err)
	}
	// Stacks the release dropped go first: a renamed stack may reuse their
	// container names. Volumes and data/ stay; a rollback starts them again.
	if len(p.Removed) > 0 {
		d.Logf("%s: stopping removed stacks: %s", n.Name, strings.Join(p.Removed, ", "))
		cmd := "bash " + remote.Quote(pathsOf(n).live+"/node.sh") + " down"
		for _, s := range p.Removed {
			cmd += " " + remote.Quote(s)
		}
		if err := d.R.Run(ctx, n.Name, cmd, nil, d.Out); err != nil {
			return d.rollback(ctx, p, nil, fmt.Errorf("%s: stopping removed stacks: %w", n.Name, err))
		}
	}
	var started [][]string
	for _, phase := range p.Phases {
		for _, s := range phase {
			id := n.Name + "/" + s
			if d.Hook != nil {
				if h := d.Hook(id); h != nil {
					if err := h(); err != nil {
						return d.rollback(ctx, p, started, fmt.Errorf("%s: pre-update hook: %w", id, err))
					}
				}
			}
		}
		if len(phase) == 1 {
			d.Logf("%s: starting %s", n.Name, phase[0])
		} else {
			d.Logf("%s: starting in parallel: %s", n.Name, strings.Join(phase, ", "))
		}
		started = append(started, phase)
		if err := d.start(ctx, n, phase, p.Recreate, p.ChangedFiles); err != nil {
			return d.rollback(ctx, p, started, fmt.Errorf("%s: %w", n.Name, err))
		}
	}
	d.prune(ctx, n, to)
	d.Logf("%s: %s deployed ✓", n.Name, to.Short())
	return nil
}

func (d *Deployer) rollback(ctx context.Context, p *Plan, started [][]string, cause error) error {
	n := p.Node
	if p.From.Digest == "" {
		return fmt.Errorf("%w — first deploy on %s, nothing to roll back to", cause, n.Name)
	}
	d.Logf("%s: %v; rolling back to %s", n.Name, cause, p.From.Short())
	if _, err := d.Prepare(ctx, n, p.From.Digest, false); err != nil { // re-extracts it if it was pruned
		return fmt.Errorf("%w — AND rollback failed: %v", cause, err)
	}
	to := p.To
	to.Previous = p.From.Digest
	if err := d.sync(ctx, n, p.From, to); err != nil {
		return fmt.Errorf("%w — AND rollback failed: %v", cause, err)
	}
	var errs []string
	if len(p.Removed) > 0 { // stopped by this deploy; the previous release has them
		if err := d.start(ctx, n, p.Removed, false, nil); err != nil {
			errs = append(errs, err.Error())
		}
	}
	for _, phase := range started {
		if err := d.start(ctx, n, phase, false, p.ChangedFiles); err != nil { // the same files changed back
			errs = append(errs, err.Error())
		}
	}
	if len(errs) > 0 {
		return fmt.Errorf("%w — rolled back to %s, but not healthy: %s", cause, p.From.Short(), strings.Join(errs, "; "))
	}
	return fmt.Errorf("%w — rolled back to %s", cause, p.From.Short())
}

// prune keeps the newest Keep releases (always the deployed and previous
// one) and drops dangling bundle images.
func (d *Deployer) prune(ctx context.Context, n homecfg.Node, cur Release) {
	p := pathsOf(n)
	keep := []string{strings.TrimPrefix(cur.Digest, "sha256:"), strings.TrimPrefix(cur.Previous, "sha256:")}
	script := fmt.Sprintf(`cd %s 2>/dev/null || exit 0
ls -1dt -- */ 2>/dev/null | tail -n +%d | while IFS= read -r r; do
  r=${r%%/}; [ "$r" = %s ] || [ "$r" = %s ] || rm -rf -- "$r"
done
docker image prune -f --filter label=homelab.bundle=true >/dev/null 2>&1 || true`,
		remote.Quote(p.releases), Keep+1, remote.Quote(keep[0]), remote.Quote(keep[1]))
	if err := d.R.Run(ctx, n.Name, script, nil, nil); err != nil {
		d.Logf("%s: pruning old releases: %v", n.Name, err)
	}
}

// restartMounting restarts the services of a stack that bind-mount one of
// files (relative to the stack directory): compose up leaves them running on
// the old content, since their compose definition is unchanged.
func (d *Deployer) restartMounting(ctx context.Context, n homecfg.Node, dir, name string, files []string) error {
	if len(files) == 0 {
		return nil
	}
	node := remote.Quote(dir + "/node.sh")
	cfg, err := d.R.Output(ctx, n.Name, "bash "+node+" compose "+remote.Quote(name)+" config --format json")
	if err != nil {
		return fmt.Errorf("reading compose config: %w", err)
	}
	svcs, err := servicesMounting([]byte(cfg), dir+"/"+name, files)
	if err != nil || len(svcs) == 0 {
		return err
	}
	d.Logf("%s: restarting %s (mounted files changed)", n.Name, strings.Join(svcs, ", "))
	cmd := "bash " + node + " compose " + remote.Quote(name) + " restart"
	for _, s := range svcs {
		cmd += " " + remote.Quote(s)
	}
	return d.R.Run(ctx, n.Name, cmd, nil, d.Out)
}

// servicesMounting returns, sorted, the services in a `docker compose config
// --format json` document with a bind mount of one of files (paths relative
// to stackDir) or of a directory holding one.
func servicesMounting(cfg []byte, stackDir string, files []string) ([]string, error) {
	var doc struct {
		Services map[string]struct {
			Volumes []struct {
				Type   string `json:"type"`
				Source string `json:"source"`
			} `json:"volumes"`
		} `json:"services"`
	}
	if err := json.Unmarshal(cfg, &doc); err != nil {
		return nil, fmt.Errorf("parsing compose config: %w", err)
	}
	var out []string
	for name, svc := range doc.Services {
	vols:
		for _, v := range svc.Volumes {
			if v.Type != "bind" || v.Source == "" {
				continue
			}
			src := strings.TrimSuffix(v.Source, "/")
			for _, f := range files {
				abs := stackDir + "/" + f
				if abs == src || strings.HasPrefix(abs, src+"/") {
					out = append(out, name)
					break vols
				}
			}
		}
	}
	sort.Strings(out)
	return out, nil
}
