<div align="center">

<img src="src-tauri/icons/128x128@2x.png" alt="LockPad Logo" width="110" />

# LockPad

---

**Suas anotações rápidas, arquivos privados e chat criptografado em um só lugar.**

Notas adesivas flutuantes para **Windows** e **Linux** com cofre criptografado oculto, widget estilo Rainmeter na área de trabalho e compartilhamento P2P ponta a ponta pela Internet ou rede local. **100% local-first, código aberto, sem contas e sem servidores na nuvem.**

[![Download](https://img.shields.io/badge/download-v2.2.5-e65c3a?style=flat-square)](https://github.com/Gartuja/LockPad/releases/latest)
[![Platforms](https://img.shields.io/badge/plataforma-Windows%20%7C%20Linux-3b82f6?style=flat-square)](https://github.com/Gartuja/LockPad/releases/latest)
[![Criptografia](https://img.shields.io/badge/criptografia-Argon2id%20%2B%20XChaCha20--Poly1305-10b981?style=flat-square)](#níveis-de-segurança-e-arquitetura-criptográfica)
[![Licença](https://img.shields.io/badge/licença-MIT-6366f1?style=flat-square)](LICENSE)

<a href="https://buymeacoffee.com/gartuja" target="_blank">
  <img src="https://img.shields.io/badge/☕_Me_pague_um_café-Buy_Me_a_Coffee-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=000000" alt="Buy Me A Coffee" height="40" />
</a>

<br/><br/>

<table>
  <tr>
    <td align="center" width="33%">
      <img src="docs/screenshots/lockpad-main.jpg" alt="Tela Principal do LockPad" width="260" /><br/>
      <sub><b>Tela Principal & Notas Rápidas</b></sub>
    </td>
    <td align="center" width="33%">
      <img src="docs/screenshots/lockpad-settings.jpg" alt="Configurações e Segurança do Cofre" width="260" /><br/>
      <sub><b>Configurações, Idioma & Segurança</b></sub>
    </td>
  <td align="center" width="33%">
      <img src="docs/screenshots/lockpad-share.jpg" alt="Compartilhamento e Chat Privado" width="260" /><br/>
      <sub><b>Compartilhamento & Chat Privado P2P</b></sub>
    </td>
  </tr>
</table>

</div>

---

## O que é o Lockpad?

O **LockPad** foi projetado para parecer um bloco de notas adesivas simples e leve no dia a dia, mas esconde um **cofre criptografado** e um **sistema completo de transferência P2P e chat privado** sem depender de nenhum servidor de terceiros para guardar seus dados.

### 1. Notas Adesivas, Mídia e Organização
- **Temas Claro e Escuro em Português, Inglês e Espanhol**
- **Notas Ricas & Checklists Interativas:** Formatação com **Negrito**, *Itálico*, ~~Riscado~~ e <u>Sublinhado</u> tanto em texto livre quanto dentro de itens de lista de tarefas (`Checklists`).
- **Personalização Completa por Nota:**
  - **10 paletas de cores**, **15 estilos de fontes** (alinhadas e com fallback nativo para Windows e Linux) e tamanho de fonte ajustável (`11px` a `26px`).
  - **Plano de fundo personalizado:** Defina imagens (`JPEG`, `PNG`) ou **GIFs animados** como papel de parede de qualquer nota.
  - **Anexos de Qualquer Arquivo (Notas Normais e Cofre):** Anexe fotos, GIFs, vídeos (`.mp4`), áudios (`.mp3`) e documentos diretamente dentro de qualquer nota com player embutido e exportação segura.

### 2. Notas Flutuantes, Overlay & Widget Estilo Rainmeter
- **Soltar na Área de Trabalho:** Arraste ou destaque qualquer nota para transformá-la em uma janela independente com sincronização em tempo real.
- **Modo Overlay (Sempre no Topo):** Fixa a nota acima de outros programas e protege contra o comando `Win+D` ("Mostrar Área de Trabalho") do Windows.
- **Modo Widget na Área de Trabalho (Estilo Rainmeter):** Mantém a nota fixada diretamente no papel de parede, atrás dos aplicativos abertos, permanecendo visível após `Win+D`.

### 3. Compartilhamento e Chat Privado P2P (Internet e Rede Local)
- **Sala Online pela Internet (Zero Config):** Crie uma sala com código único de 60 bits (`LP-XXXX-YYYY-ZZZZ`) sem precisar abrir portas no roteador nem expor seu IP manualmente. A conexão fecha túnel direto P2P via **WebRTC** com sinalização criptografada (`Argon2id` + `XChaCha20-Poly1305`).
- **Rede Local / VPN (`LAN`):** Descoberta automática na rede local via beacon UDP e suporte direto para VPNs (`Tailscale`, `Radmin VPN`, `ZeroTier`) com PIN de 8 caracteres (`IP:Porta#PIN`).
- **Reconexão Automática & Indicador Persistente:** Se você fechar a janela do chat enquanto espera alguém entrar, a barra inferior mostra o status `Aguardando conexão`; se a internet oscilar no meio de um envio, o LockPad tenta reconectar automaticamente na mesma sala.
- **Chat Privado & Envio de Notas/Arquivos:** Troque mensagens em tempo real e envie arquivos locais, notas normais, notas secretas do cofre ou arquivos do cofre com escolha no destino (**Salvar em Nota Normal**, **Salvar Criptografado no Cofre** ou **Exportar para Pasta**).
- **Histórico Criptografado com Isolamento do Cofre:** Conversas e arquivos normais ficam salvos localmente em formato criptografado para consulta ou exclusão; itens enviados ou recebidos com origem **Cofre** nunca são persistidos fora do Cofre Criptografado.

---

## Níveis de Segurança e Arquitetura Criptográfica

O LockPad foi construído em **Rust nativo** (sem `println!` em produção e com tratamento seguro de erros sem `unwrap()` em rotas de rede ou protocolo) com foco em resistência contra acesso físico indevido, análise de memória, captura de tela, adulteração de atualizações e força bruta:

| Camada | Tecnologia Aplicada | Proteção Oferecida |
| :--- | :--- | :--- |
| **Derivação de Chave** | **Argon2id** (`128 MiB` RAM, `4` iterações, `4` threads, salt de `256 bits`) + mínimo de `8` caracteres | Dificulta ataques offline contra o arquivo do cofre, com serialização anti-corrida (`auth_lock`) nas tentativas de desbloqueio. |
| **Criptografia de Arquivos & Cofre** | **XChaCha20-Poly1305 (AEAD)** em blocos de `256 KiB` | Criptografia autenticada com nonce de `192 bits` (sem reuso) e AAD único por arquivo/chunk (`blob_id:chunk_idx`). |
| **Chave Mestra & Recuperação** | DEK aleatória de `256 bits` + Chave de Recuperação `X25519` de 24 caracteres | A chave privada de recuperação nunca é armazenada no disco; o cofre guarda apenas a chave pública efêmera vinculada à DEK. |
| **Gatilho Discreto (Stealth)** | Entrada silenciosa por digitação em qualquer nota (`Ctrl+Shift+K`) com backoff exponencial | Ao reconhecer a senha mestre na nota pública, a frase é removida antes de gravar no disco; rajadas suspeitas via IPC acionam cooldown e lockout. |
| **Higiene de Memória RAM** | `Zeroizing` + `ZeroizeOnDrop` em `VaultManifest`, chaves, leitura por faixas (`Range` <= `8 MiB`) e limpeza de DPAPI | Notas descriptografadas, `DEK` e chaves em memória são zeradas ao bloquear (`Ctrl+Shift+L`), no auto-lock ou ao sair; buffers DPAPI são zerados antes de `LocalFree`. |
| **P2P Ponta a Ponta (E2EE)** | **X25519** + `PSK` endurecida via **Argon2id** (salgada com nonces da sessão) + **SAS** de 6 dígitos + **XChaCha20-Poly1305** | Chaves efêmeras direcionais por sessão resistentes a força bruta offline contra o PIN em cenário MitM, fila FIFO, anti-replay (`seq`) e proteção anti-DoS/desync TCP. |
| **Histórico Chat em Disco** | **Windows DPAPI** (`CryptProtectData`) + `XChaCha20-Poly1305` / criação atômica `0600` sem TOCTOU (Linux) | Mensagens e arquivos normais ficam criptografados em repouso; itens do Cofre ficam restritos à RAM da sessão ativa e ao próprio Cofre. |
| **Atualizações Verificadas (`Updater`)** | Parsing estrito de URL (`https`), vinculação exata à release oficial + **SHA-256** (`constant-time`), teto anti-Zip-Bomb (`200 MiB`) e execução por argumentos posicionais | Impede redirecionamentos maliciosos (`@/?/#`), adulteração de binários e injeção de comandos nos scripts de atualização Windows/Linux. |
| **Apagamento Criptográfico** | Remoção da `DEK` empacotada, `manifest.enc`, `p2p.key` e blobs `.lpb`/`.enc` | Como todo dado do cofre já é gravado criptografado com AEAD, destruir a chave e os metadados torna blocos residuais ilegíveis sem depender de sobrescrita em SSDs. |
| **Anti-Captura & Travas Locais** | `SetWindowDisplayAffinity` (`WDA_EXCLUDEFROMCAPTURE`) na janela principal e em **todas** as pop-outs do cofre, `Hidden + System`, lock `.lockpad.guard` e ACL NTFS `(DE)` | Oculta todas as janelas secretas de capturas padrão do Windows e protege a pasta/executável contra exclusões acidentais enquanto o cofre existir. |
| **Proteção da Interface & Rotas** | **CSP** restritiva (`script-src 'self'; object-src 'none'`), Sanitização HTML AST, cabeçalhos HTTP sanitizados, bloqueio de symlinks e anti-path-traversal | Bloqueia XSS, acesso cross-origin às mídias internas (`vault://` / `pubmedia://`), falhas por MIME malicioso e fuga de diretórios (`../`). |

### Boas Práticas & Modelo de Ameaça (Transparência)

- **Força da Senha Mestra:** O LockPad exige no mínimo **8 caracteres** ao criar ou alterar a senha do cofre, mas recomenda-se fortemente usar uma frase longa e única, pois senhas fracas continuam sujeitas a ataques offline se o `vault.meta` for copiado.
- **Metadados de Sinalização WebRTC (Modo Internet):** Embora mensagens, notas e arquivos trafeguem diretamente ponto a ponto com E2EE, a sinalização inicial pela internet utiliza o relay público `ntfy.sh` (payloads cifrados via Argon2id + AEAD com janela de `10 min`) e servidores STUN públicos para descoberta de NAT/IP. Para anonimato de rede completo, use a aba **Rede Local / VPN** sobre uma VPN de confiança.
- **Confirmação Visual SAS:** Sempre compare o código **SAS de 6 dígitos** (`Código E2EE`) exibido nos dois computadores antes de transferir dados altamente sensíveis pela internet ou rede pública.
- **Limites do Sistema Operacional (SSDs & Mesmo Contexto de Usuário):** Travas NTFS, permissões `0600` no Linux e anti-captura no Windows protegem contra usuários comuns e vazamentos acidentais, mas não impedem ataques caso um malware com privilégios administrativos já esteja executando na mesma sessão do usuário.

---

## Benefícios

- **Zero Nuvem, Zero Rastreamento:** Seus segredos nunca saem do seu computador, exceto quando você compartilha diretamente ponto a ponto com alguém de sua confiança.
- **Discrição Total no Dia a Dia:** Para quem olha de fora, é apenas um aplicativo elegante de post-its na área de trabalho — só quem conhece a senha ou frase mestre acessa o cofre oculto.
- **Pronto para Uso em Qualquer PC:** Leve na pasta como versão portátil protegida ou instale no sistema com menu de bandeja discreto.
- **Compartilhamento Direto sem Intermediários:** Envie fotos, vídeos, áudios, documentos ou notas inteiras criptografadas para o cofre de outro computador em segundos.

---

## Download

Baixe a versão mais recente para **Windows** (`LockPad-v2.2.5-win64.zip` portátil + instalador ou `LockPad_2.2.5_x64-setup.exe`, além do arquivo `SHA256SUMS-windows.txt`) ou **Linux** (`.AppImage`, `.deb`, `.zip` + `SHA256SUMS-linux.txt`) diretamente na página de releases:

- [Releases Oficiais no GitHub](https://github.com/Gartuja/LockPad/releases/latest)

---

## Compilação a partir do Código-Fonte

### Pré-requisitos
- **Comum:** Node.js 20+, Rust (`stable`)
- **Windows:** Microsoft Edge WebView2 Runtime
- **Linux (Debian / Ubuntu):**
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf
  ```

### Desenvolvimento e Build
```bash
npm install
cargo test --manifest-path src-tauri/Cargo.toml
npx tauri build
```
