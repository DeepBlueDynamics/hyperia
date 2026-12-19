// No MCP credentials or tool access. Fetch version metadata only.
export const PUBLISHED_VERSION_URL = 'https://deepbluedynamics.com/api/hyperia/version'
export const DEFAULT_INSTALL_SH = 'https://deepbluedynamics.com/hyperia/install.sh'
export const DEFAULT_INSTALL_PS1 = 'https://deepbluedynamics.com/hyperia/install.ps1'

async function request(url, label) {
	let reply
	try {
		reply = await fetch(url, {
			method: 'GET',
			redirect: 'error',
			credentials: 'omit',
			cache: 'no-store',
			signal: AbortSignal.timeout(8000)
		})
	} catch {
		throw Error(label + ' unreachable.')
	}
	if (!reply.ok) throw Error(label + ' returned HTTP ' + reply.status + '.')
	return reply.text()
}

function parseVersionBody(body, label) {
	let value = body.trim()
	let meta = null
	try {
		const data = JSON.parse(value)
		if (data && typeof data === 'object' && !Array.isArray(data)) {
			meta = data
			value = data.version ?? data.tag_name
		} else if (typeof data === 'string') {
			value = data
		}
	} catch {
		/* the version service may also serve plain text */
	}
	if (typeof value !== 'string' || !/^v?\d+\.\d+(\.\d+)?$/.test(value) || value.length > 48) {
		throw Error('Invalid ' + label + ' version.')
	}
	return {version: value.replace(/^v/i, ''), meta}
}

function safeHttpsUrl(raw, fallback) {
	if (typeof raw !== 'string') return fallback
	try {
		const u = new URL(raw.trim())
		return u.protocol === 'https:' && !u.username && !u.password ? u.href : fallback
	} catch {
		return fallback
	}
}

// Only an explicit update check contacts the public service. No bearer token,
// redirects, install scripts or shell invocation on either read-only GET.
export async function fetchVersionInfo(origin) {
	const running = parseVersionBody(await request(origin + '/api/status', 'Hyperia status'), 'installed').version
	const pub = parseVersionBody(await request(PUBLISHED_VERSION_URL, 'Hyperia releases'), 'published')
	const latest = pub.version
	const left = running.split('.').map(BigInt)
	const right = latest.split('.').map(BigInt)
	let delta = 0n
	for (let i = 0; i < 3 && delta === 0n; i++) delta = (right[i] ?? 0n) - (left[i] ?? 0n)
	const status = delta === 0n ? 'up-to-date' : delta < 0n ? 'ahead' : 'available'
	const summary =
		status === 'up-to-date'
			? 'Hyperia v' + running + ' is up to date.'
			: status === 'ahead'
				? 'Hyperia v' + running + ' is ahead of published v' + latest + '.'
				: 'Hyperia v' + running + ' installed · v' + latest + ' available.'
	return {
		running,
		latest,
		status,
		summary,
		htmlUrl: safeHttpsUrl(pub.meta?.html_url, 'https://deepbluedynamics.com/hyperia'),
		installSh: safeHttpsUrl(pub.meta?.install_sh, DEFAULT_INSTALL_SH),
		installPs1: safeHttpsUrl(pub.meta?.install_ps1, DEFAULT_INSTALL_PS1)
	}
}

export async function checkVersion(origin) {
	return (await fetchVersionInfo(origin)).summary
}
