# Adds the captcha request limit (config/nginx/own-proxy.example.conf) to the nginx server blocks of one
# domain. install.sh runs it over every file of the host's nginx config (nginx -T) and shows the changes first.
#
#   awk -v dom=f0ck.example -v zone=/tmp/zone.conf -v status=1 -f scripts/own-nginx-limit.awk site.conf > site.conf.new
#
# zone: a file with the maps and limit_req_zone, put in front of the first block changed (empty: the config
# has the zone "captcha" already). status=1: also answer with 429 (the config sets no limit_req_status).
#
# Changed is every server {} whose server_name has `dom`, that proxies somewhere and doesn't use the zone
# yet. A location with a limit_req of its own doesn't inherit the server's, so it gets the line as well.

function code(s) { sub(/#.*/, "", s); return s }
function count(s, ch,   t) { t = code(s); return gsub(ch, "", t) }
function indent(s) { sub(/[^ \t].*/, "", s); return s }

function flush(   i, j, k, w, c, s, hit, proxies, has, loc, done, ind, l) {
    hit = 0; proxies = 0; has = 0; loc = 0
    for (i = 1; i <= n; i++) {
        c = code(b[i])
        if (c ~ /^[ \t]*server_name[ \t]/) {
            s = c; sub(/^[ \t]*server_name[ \t]+/, "", s); sub(/;.*/, "", s)
            k = split(s, w, /[ \t]+/)
            for (j = 1; j <= k; j++) if (tolower(w[j]) == tolower(dom)) hit = 1
        }
        if (c ~ /(^|[ \t{;])proxy_pass[ \t]/) proxies = 1
        if (c ~ /limit_req[ \t].*zone=captcha([ \t;]|$)/) has = 1
        if (!loc && ds[i] == sd + 1 && c ~ /^[ \t]*location[ \t]/) loc = i
    }
    if (!hit || !proxies || has || !loc) { for (i = 1; i <= n; i++) print b[i]; return }

    if (zone != "") {
        ind = indent(b[1])
        print ind "# >>> f0ckm captcha limit (install.sh added this)"
        while ((getline l < zone) > 0) print (l == "" ? "" : ind l)
        close(zone)
        print ind "# <<< f0ckm captcha limit"
        zone = ""
    }
    for (i = 1; i <= n; i++) {
        for (k in done) if (k + 0 > ds[i]) delete done[k]
        if (i == loc) {
            print indent(b[i]) "# f0ckm: how many captchas one address may ask for (zone: see above or nginx -T)"
            print indent(b[i]) "limit_req zone=captcha burst=40 nodelay;"
            if (status) print indent(b[i]) "limit_req_status 429;"
            print ""
        }
        if (ds[i] > sd + 1 && code(b[i]) ~ /^[ \t]*limit_req[ \t]/ && !(ds[i] in done)) {
            done[ds[i]] = 1
            print indent(b[i]) "limit_req zone=captcha burst=40 nodelay;"
        }
        print b[i]
    }
}

{
    if (!inb && code($0) ~ /^[ \t]*server[ \t]*(\{|$)/) { inb = 1; sd = depth; n = 0; opened = 0 }
    start = depth
    depth += count($0, "\\{") - count($0, "\\}")
    if (!inb) { print; next }
    n++; b[n] = $0; ds[n] = start
    if (depth > sd) opened = 1
    if (opened && depth <= sd) { flush(); inb = 0 }
}

END { if (inb) for (i = 1; i <= n; i++) print b[i] }
