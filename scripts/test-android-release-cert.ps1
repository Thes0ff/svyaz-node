# Run only the certificate parser; the release script has build-time side effects.
$ErrorActionPreference = 'Stop'
$path = Join-Path $PSScriptRoot 'build-android-release.ps1'
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($path, [ref]$null, [ref]$errors)
if ($errors) { throw ($errors -join "`n") }
$parser = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
        $node.Name -eq 'Test-ApkCertificate'
}, $false)
if (-not $parser) { throw 'Missing Test-ApkCertificate' }
. ([scriptblock]::Create($parser.Extent.Text))

$expected = 'ab' * 32
$other = 'cd' * 32
$legacy = "Signer #1 certificate SHA-256 digest: $expected"
$v2 = "V2 Signer: certificate SHA-256 digest: $expected"
$v3 = "V3 Signer: certificate SHA-256 digest: $($expected.ToUpperInvariant())"
$cases = @(
    @{ name = 'legacy'; lines = @('Number of signers: 1', $legacy); ok = $true }
    @{ name = 'legacy numbered'; lines = @($legacy.Replace('#1', '#12')); ok = $true }
    @{ name = 'v3 only'; lines = @($v3); ok = $true }
    @{ name = 'v3.1'; lines = @($v3.Replace('V3', 'V3.1')); ok = $true }
    @{ name = 'v2 + v3'; lines = @('Number of signers: 1', $v2, $v3); ok = $true }
    @{ name = 'foreign'; lines = @($legacy.Replace($expected, $other)); ok = $false }
    @{ name = 'mixed schemes'; lines = @($v3, $v2.Replace($expected, $other)); ok = $false }
    @{ name = 'mixed formats'; lines = @($legacy.Replace($expected, $other), $v3); ok = $false }
    @{ name = 'multiple signers'; lines = @($legacy, 'Number of signers: 2'); ok = $false }
    @{ name = 'invalid count'; lines = @('Number of signers: 10', $v3); ok = $false }
    @{ name = 'missing'; lines = @("Signer #1 public key SHA-256 digest: $expected"); ok = $false }
    @{ name = 'short'; lines = @($v2.TrimEnd('b')); ok = $false }
    @{ name = 'overlong'; lines = @($v3, "${v2}0"); ok = $false }
)
foreach ($case in $cases) {
    $actual = Test-ApkCertificate $case.lines $expected
    if ($actual -isnot [bool] -or $actual -ne $case.ok) { throw "Failed: $($case.name)" }
}
Write-Host "Passed $($cases.Count) APK certificate checks"
