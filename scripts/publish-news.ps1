[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Id,
    [Parameter(Mandatory)][string]$Title,
    [Parameter(Mandatory)][string]$Body,
    [ValidateSet('news', 'release')][string]$Kind,
    [string]$ServerVersion,
    [string]$File = (Join-Path (Split-Path $PSScriptRoot -Parent) 'news.json'),
    [string]$Key = (Join-Path $HOME '.svyaz-keys/community.key'),
    [ValidatePattern('\A[0-9]+\z')][string]$PublishedAt,
    [Alias('WhatIf')][switch]$DryRun
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$path = (Resolve-Path -LiteralPath $File).Path
if ($PSBoundParameters.ContainsKey('PublishedAt')) {
    $timestamp = 0L
    if (![long]::TryParse($PublishedAt, [ref]$timestamp) -or $timestamp -le 0 -or $timestamp -gt 9007199254740991L) {
        throw 'PublishedAt должен быть целым числом от 1 до 9007199254740991 (Unix ms)'
    }
}

# The server CLI only exposes community-keygen and community-sign. Use Node's
# Ed25519 verifier with the same pinned public key and schema-1 payload as Rust.
$source = [IO.File]::ReadAllText((Join-Path $root 'crates/server/src/community.rs'))
if ($source -cnotmatch '(?m)^const COMMUNITY_NEWS_PUBKEY_B64: &str = "([A-Za-z0-9+/]{43}=)";') {
    throw 'Не найден публичный ключ ленты'
}
$publicKey = $Matches[1]
function Read-VerifiedFeed([string]$FeedPath, [string]$ExpectedJson) {
    # Base64 keeps Windows PowerShell's native pipeline encoding out of the signed bytes.
    $verify = @'
const { verify } = require('node:crypto');
const [input, expected] = require('node:fs').readFileSync(0, 'ascii').trim().split(':');
const bytes = Buffer.from(input, 'base64');
if (bytes.length > 2 * 1024 * 1024) throw Error('Feed too large');
const { signature, ...feed } = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes));
if (typeof signature !== 'string') process.exit(1);
const sig = Buffer.from(signature, 'base64');
const key = { kty: 'OKP', crv: 'Ed25519', x: Buffer.from(process.argv[1], 'base64').toString('base64url') };
const canonical = data => JSON.stringify(data, (_, v) => {
    if (typeof v === 'number' && !Number.isSafeInteger(v)) throw Error('Unsafe integer');
    if (!v || typeof v !== 'object' || Array.isArray(v)) return v;
    return Object.fromEntries(Object.keys(v).sort().map(k => [k, v[k]]));
});
const payload = canonical(feed);
if (expected && payload !== canonical(JSON.parse(Buffer.from(expected, 'base64')))) process.exit(1);
if (feed.schema !== 1 || sig.toString('base64') !== signature ||
    !verify(null, Buffer.from(payload), { key, format: 'jwk' }, sig)) process.exit(1);
process.stdout.write(Buffer.from(payload).toString('base64'));
'@
    $encoded = [Convert]::ToBase64String([IO.File]::ReadAllBytes($FeedPath))
    if ($ExpectedJson) { $encoded += ':' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($ExpectedJson)) }
    $verified = $encoded | node -e $verify $publicKey
    if ($LASTEXITCODE -ne 0 -or !$verified) { throw "Не удалось проверить подпись: $FeedPath" }
    [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($verified)) | ConvertFrom-Json
}

$feed = Read-VerifiedFeed $path
$post = $feed.posts | Where-Object { $_.id -ceq $Id }
if ($null -eq $post) {
    $post = [pscustomobject]@{
        id = $Id
        revision = 0
        kind = 'news'
        published_at = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        title = ''
        body = ''
    }
    $feed.posts = @($feed.posts) + $post
}
$post.revision = [long]$post.revision + 1
if ($PublishedAt) { $post.published_at = $timestamp }
$post.title = $Title
$post.body = $Body
if ($Kind) { $post.kind = $Kind.ToLowerInvariant() }
if ($ServerVersion) {
    $post | Add-Member -NotePropertyName server_version -NotePropertyValue $ServerVersion -Force
}

$json = $feed | ConvertTo-Json -Depth 16
if ($DryRun) {
    $json
    return
}

$Key = (Resolve-Path -LiteralPath $Key).Path
$draft = Join-Path (Split-Path $path -Parent) ([IO.Path]::GetRandomFileName())
Push-Location $root
try {
    [IO.File]::WriteAllText($draft, $json, [Text.UTF8Encoding]::new($false))
    . .\scripts\env.ps1
    cargo run -q -p messeger-server --bin svyaz-server -- community-sign --key $Key --file $draft
    if ($LASTEXITCODE -ne 0) { throw 'Не удалось подписать новости' }
    $null = Read-VerifiedFeed $draft $json
    [IO.File]::Replace($draft, $path, [System.Management.Automation.Language.NullString]::Value)
} finally {
    Remove-Item -LiteralPath $draft -Force -ErrorAction SilentlyContinue
    Pop-Location
}
