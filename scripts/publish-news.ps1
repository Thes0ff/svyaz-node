[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Id,
    [Parameter(Mandatory)][string]$Title,
    [Parameter(Mandatory)][string]$Body,
    [ValidateSet('news', 'release')][string]$Kind,
    [string]$ServerVersion,
    [string]$File = (Join-Path (Split-Path $PSScriptRoot -Parent) 'news.json'),
    [string]$Key = (Join-Path $HOME '.svyaz-keys/community.key')
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$path = (Resolve-Path -LiteralPath $File).Path
$Key = (Resolve-Path -LiteralPath $Key).Path
$draft = Join-Path (Split-Path $path -Parent) ([IO.Path]::GetRandomFileName())
$feed = Get-Content -Raw -Encoding UTF8 $path | ConvertFrom-Json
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
$post.title = $Title
$post.body = $Body
if ($Kind) { $post.kind = $Kind.ToLowerInvariant() }
if ($ServerVersion) {
    $post | Add-Member -NotePropertyName server_version -NotePropertyValue $ServerVersion -Force
}

Push-Location $root
try {
    [IO.File]::WriteAllText($draft, ($feed | ConvertTo-Json -Depth 16), [Text.UTF8Encoding]::new($false))
    . .\scripts\env.ps1
    cargo run -q -p messeger-server --bin svyaz-server -- community-sign --key $Key --file $draft
    if ($LASTEXITCODE -ne 0) { throw 'Не удалось подписать новости' }
    [IO.File]::Replace($draft, $path, [System.Management.Automation.Language.NullString]::Value)
} finally {
    Remove-Item -LiteralPath $draft -Force -ErrorAction SilentlyContinue
    Pop-Location
}
