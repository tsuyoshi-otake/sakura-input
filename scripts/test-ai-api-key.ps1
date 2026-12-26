#Requires -Version 7.0
<#
.SYNOPSIS
    Probe the saved Sakura Input AI key against the configured Responses endpoint.

.DESCRIPTION
    Reads the bound Credential Manager record only when its provider, endpoint
    and authentication mode match the probe. Profile values come from
    HKCU\SOFTWARE\SakuraInput\Preferences. The key stays in process memory.

    Exit 0 only when both GET /models and POST /responses (gpt-6-luna)
    succeed. A 401 means the stored key is rejected; 403/404 usually means
    the account cannot use that model.

.EXAMPLE
    pwsh -NoProfile -File scripts\test-ai-api-key.ps1
#>
[CmdletBinding()]
param(
    [string]$Endpoint,
    [ValidateSet('Bearer', 'ApiKey')]
    [string]$Auth
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Target = 'SakuraInput/AI/APIKey/v2'
$Model = 'gpt-6-luna'
$PrefPath = 'HKCU:\SOFTWARE\SakuraInput\Preferences'

function Write-Result {
    param([string]$Name, [string]$Value)
    [Console]::Out.WriteLine(("{0}`t{1}" -f $Name, $Value))
}

function Read-SavedApiKey {
    param([byte[]]$Binding)
    if (-not ('SakuraAiKeyProbe' -as [type])) {
        Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class SakuraAiKeyProbe {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {
    public uint Flags;
    public uint Type;
    public string TargetName;
    public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
    public uint CredentialBlobSize;
    public IntPtr CredentialBlob;
    public uint Persist;
    public uint AttributeCount;
    public IntPtr Attributes;
    public string TargetAlias;
    public string UserName;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL_ATTRIBUTE {
    public string Keyword;
    public uint Flags;
    public uint ValueSize;
    public IntPtr Value;
  }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool CredRead(string target, uint type, uint flags, out IntPtr cred);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern void CredFree(IntPtr cred);
  public static byte[] ReadUtf8Blob(string target, byte[] binding) {
    IntPtr raw;
    if (!CredRead(target, 1, 0, out raw) || raw == IntPtr.Zero) {
      return null;
    }
    try {
      var cred = (CREDENTIAL)Marshal.PtrToStructure(raw, typeof(CREDENTIAL));
      const int chunkSize = 256;
      int count = (binding.Length + chunkSize - 1) / chunkSize;
      if (cred.AttributeCount != count || cred.Attributes == IntPtr.Zero) {
        return null;
      }
      for (int i = 0; i < count; i++) {
        int offset = i * chunkSize;
        int length = Math.Min(chunkSize, binding.Length - offset);
        bool found = false;
        for (int j = 0; j < count; j++) {
          IntPtr entry = IntPtr.Add(cred.Attributes, j * Marshal.SizeOf<CREDENTIAL_ATTRIBUTE>());
          var attribute = Marshal.PtrToStructure<CREDENTIAL_ATTRIBUTE>(entry);
          if (attribute.Keyword != "SakuraInputBinding" + i ||
              attribute.ValueSize != length || attribute.Value == IntPtr.Zero) {
            continue;
          }
          found = true;
          for (int k = 0; k < length; k++) {
            if (Marshal.ReadByte(attribute.Value, k) != binding[offset + k]) {
              found = false;
              break;
            }
          }
          if (found) break;
        }
        if (!found) return null;
      }
      if (cred.CredentialBlob == IntPtr.Zero || cred.CredentialBlobSize == 0) {
        return null;
      }
      if (cred.CredentialBlobSize > 2048) {
        throw new InvalidOperationException("oversized");
      }
      byte[] bytes = new byte[cred.CredentialBlobSize];
      Marshal.Copy(cred.CredentialBlob, bytes, 0, (int)cred.CredentialBlobSize);
      return bytes;
    } finally {
      CredFree(raw);
    }
  }
}
"@
    }
    $bytes = [SakuraAiKeyProbe]::ReadUtf8Blob($Target, $Binding)
    if ($null -eq $bytes) { return $null }
    try {
        return [Text.UTF8Encoding]::new($false, $true).GetString($bytes)
    } finally {
        [Array]::Clear($bytes, 0, $bytes.Length)
    }
}

function Read-AiPreferences {
    $provider = 0
    $authDword = $null
    $savedEndpoint = ''
    if (Test-Path $PrefPath) {
        $prefs = Get-ItemProperty -Path $PrefPath
        if ($prefs.PSObject.Properties['AiProvider']) { $provider = [int]$prefs.AiProvider }
        if ($prefs.PSObject.Properties['AiAuth']) { $authDword = [int]$prefs.AiAuth }
        if ($prefs.PSObject.Properties['AiEndpoint'] -and -not [string]::IsNullOrWhiteSpace($prefs.AiEndpoint)) {
            $savedEndpoint = [string]$prefs.AiEndpoint
        }
    }
    if ($provider -notin 0..5) {
        throw 'AI provider value is unknown. Verify the Sakura Input settings.'
    }
    if (-not $savedEndpoint -and $provider -eq 0) {
        $savedEndpoint = 'https://api.openai.com/v1'
    }
    $authName = switch ($authDword) {
        0 { 'Bearer' }
        1 { 'ApiKey' }
        2 { 'None' }
        default {
            if ($provider -eq 1) { 'ApiKey' }
            elseif ($provider -eq 5) { 'None' }
            else { 'Bearer' }
        }
    }
    [pscustomobject]@{
        Provider = $provider
        Auth     = $authName
        Endpoint = $savedEndpoint.Trim().TrimEnd('/')
    }
}

function Invoke-JsonProbe {
    param(
        [string]$Name,
        [string]$Method,
        [string]$Url,
        [hashtable]$Headers,
        [string]$JsonBody
    )
    $request = @{
        Uri = $Url
        Method = $Method
        Headers = $Headers
        MaximumRedirection = 0
        SkipHttpErrorCheck = $true
        AllowUnencryptedAuthentication = $true # Only the validated loopback HTTP case.
    }
    if ($Method -eq 'POST') {
        $request.ContentType = 'application/json'
        $request.Body = $JsonBody
    }
    try {
        $response = Invoke-WebRequest @request
        $code = [int]$response.StatusCode
    } catch {
        throw 'API probe failed before receiving an accepted HTTP response.'
    }
    Write-Result ($Name + '.http') $code
    return @{ Http = $code }
}

$prefs = Read-AiPreferences
if (-not $Endpoint) { $Endpoint = $prefs.Endpoint }
if (-not $Auth) { $Auth = $prefs.Auth }
$Endpoint = $Endpoint.Trim().TrimEnd('/')

Write-Result 'provider' $prefs.Provider
Write-Result 'endpoint' $Endpoint
Write-Result 'auth' $Auth
Write-Result 'model' $Model

if ($prefs.Provider -eq 5 -or $Auth -eq 'None') {
    Write-Result 'result' 'skip_chatgpt_codex'
    Write-Output 'ChatGPT Subscription uses Codex CLI login, not an API key.'
    exit 8
}

$endpointBytes = [Text.Encoding]::UTF8.GetBytes($Endpoint)
if ($endpointBytes.Length -gt 2048 -or $Endpoint -cnotmatch '^https://[^/\s#?@\\]+(?:/[^\s#?@\\]*)?$|^http://(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?(?:/[^\s#?@\\]*)?$') {
    throw 'Endpoint must be HTTPS or loopback HTTP with no userinfo, query or fragment.'
}
$authByte = if ($Auth -eq 'ApiKey') { 1 } else { 0 }
$binding = [byte[]](@($prefs.Provider, $authByte) + $endpointBytes)
$key = Read-SavedApiKey -Binding $binding
if ([string]::IsNullOrEmpty($key)) {
    Write-Result 'credential' 'missing'
    Write-Result 'result' 'fail'
    exit 2
}
if ($key.Length -gt 2048 -or $key.IndexOfAny([char[]]("`r", "`n", "`t")) -ge 0) {
    Write-Result 'credential' 'invalid'
    Write-Result 'result' 'fail'
    $key = $null
    exit 3
}

Write-Result 'credential' 'bound'

$headers = if ($Auth -eq 'ApiKey') {
    @{ 'api-key' = $key }
} else {
    @{ Authorization = ('Bearer {0}' -f $key) }
}
$key = $null

$models = Invoke-JsonProbe -Name 'models' -Method 'GET' -Url ($Endpoint + '/models') -Headers $headers
$body = '{"model":"' + $Model + '","store":false,"instructions":"Return only the rewritten text.","input":[{"role":"user","content":[{"type":"input_text","text":"hi"}]}],"reasoning":{"effort":"low"}}'
$responses = Invoke-JsonProbe -Name 'responses' -Method 'POST' -Url ($Endpoint + '/responses') -Headers $headers -JsonBody $body
$headers.Clear()

if ($models.Http -eq 200 -and $responses.Http -ge 200 -and $responses.Http -lt 300) {
    Write-Result 'result' 'ok'
    exit 0
}

if ($models.Http -eq 401 -or $responses.Http -eq 401) {
    Write-Result 'result' 'invalid_api_key'
    exit 4
}
if ($responses.Http -eq 403 -or $responses.Http -eq 404) {
    Write-Result 'result' ('model_or_permission http={0}' -f $responses.Http)
    exit 5
}
Write-Result 'result' ('http_error models={0} responses={1}' -f $models.Http, $responses.Http)
exit 6
