<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="site/assets/duck-white.svg">
    <img alt="Quack" src="site/assets/duck-black.svg" width="104">
  </picture>
</p>

<p align="center"><a href="README.md">English</a> · <b>Português</b></p>

<p align="center">
  <a href="https://github.com/pedronalis/quack-fm/releases/latest"><img alt="Última versão" src="https://img.shields.io/github/v/release/pedronalis/quack-fm?style=flat-square&logo=github&label=Release&labelColor=0b0b0c&color=27272a"></a>
  <a href="#compilar-do-código"><img alt="Rust e egui" src="https://img.shields.io/badge/Rust-egui-27272a?style=flat-square&logo=rust&labelColor=0b0b0c"></a>
  <a href="LICENSE"><img alt="Licença GPL-3.0" src="https://img.shields.io/badge/License-GPLv3-27272a?style=flat-square&labelColor=0b0b0c"></a>
  <a href="https://ko-fi.com/pedronalis"><img alt="Apoie o Quack no Ko-fi" src="https://img.shields.io/badge/Ko--fi-Support%20Quack-27272a?style=flat-square&logo=ko-fi&labelColor=0b0b0c"></a>
</p>

# Quack: gerenciador de arquivos para Linux com colunas e Quick Look

O Quack mostra os arquivos em colunas, como o Finder do Mac. Você aperta espaço e a imagem, o vídeo, o PDF ou o documento selecionado abre numa janela de prévia, sem chamar outro programa. A busca acha arquivo pelo nome em todos os discos que você indexar e também procura texto dentro de arquivos e PDFs.

```sh
curl -fsSL https://raw.githubusercontent.com/pedronalis/quack-fm/main/install.sh | sh
```

<p align="center"><img alt="Quack na vista de colunas: a barra lateral, três colunas de pastas e uma pintura na prévia à direita" src="site/assets/pt/columns.webp" width="900"></p>

É um binário só, de uns 28 MB, feito em Rust com egui. GPL-3.0-or-later, sem anúncio e sem telemetria. O app só acessa a internet sozinho se você ligar o aviso de versão nova.

> [!WARNING]
> O Quack é beta, e ele move, renomeia e apaga arquivo de verdade. Tenha backup. O Ctrl+Z desfaz mover, copiar, renomear e mandar para a lixeira. Ele não traz de volta um arquivo que você substituiu ou apagou de vez.

## Instalar

O comando lá de cima baixa a última versão (uns 12 MB), confere o SHA-256 e instala em `~/.local`, sem root. Se faltar alguma biblioteca, ele não mexe em nada e mostra o comando que instala o que falta na sua distribuição. Para atualizar, rode de novo.

O seu gerenciador de arquivos atual continua sendo o padrão. Se quiser que as pastas e o "Mostrar na pasta" abram no Quack:

```sh
curl -fsSL https://raw.githubusercontent.com/pedronalis/quack-fm/main/install.sh | sh -s -- --default
```

| Opção | O que faz |
|---|---|
| `--default` | Abre as pastas e o "Mostrar na pasta" com o Quack e guarda quem abria antes |
| `--undo-default` | Devolve os dois para o gerenciador anterior |
| `--uninstall` | Remove o Quack e mantém as suas configurações |

O instalador e o app foram testados em contêineres limpos de Ubuntu 22.04 e 24.04, Debian 13, Fedora 44, Arch e openSUSE Tumbleweed. A minha máquina usa Fedora com Hyprland, então é aí que o Quack roda no dia a dia.

### O que precisa

- Linux x86-64 com glibc 2.35 ou mais nova (do Ubuntu 22.04, Debian 12 e Fedora 36 em diante)
- Wayland ou X11, com OpenGL
- GStreamer com os plugins "good", para vídeo e áudio

Vídeo em H.264 pede mais um pacote na maioria das distribuições:

| Distribuição | Pacote |
|---|---|
| Ubuntu, Debian | `gstreamer1.0-libav` |
| Fedora | `gstreamer1-plugin-openh264 gstreamer1-plugins-bad-free` |
| Arch | `gst-libav` |
| openSUSE | `gstreamer-plugins-bad` |

## Quatro vistas, abas e dois painéis

De `Ctrl+1` a `Ctrl+4` você troca entre colunas, lista, ícones e galeria. O painel da direita mostra a prévia e os detalhes do que está selecionado, e `Alt+P` esconde o painel. `Ctrl+T` abre uma aba e `F3` põe duas pastas lado a lado, com um comando que compara as duas.

<p align="center"><img alt="Vista de galeria: uma pintura grande em cima e uma faixa de miniaturas embaixo" src="site/assets/pt/gallery.webp" width="900"></p>

Dá para agrupar a lista e os ícones por tipo ou por data, e cada pasta lembra a sua escolha. Na vista de ícones, a pasta com fotos mostra duas delas na capa.

Tem tema escuro e claro. Nas configurações dá para mudar tamanho do texto, densidade, escala da interface até 200% e alto contraste.

<p align="center"><img alt="Vista de ícones no tema claro, com uma pasta de pinturas e uma delas na prévia à direita" src="site/assets/pt/light.webp" width="900"></p>

## Espaço abre a prévia

As setas passam para o próximo arquivo sem fechar a janela.

| | O que aparece |
|---|---|
| Imagens | PNG, JPEG, GIF, WebP, SVG, TIFF, BMP, EXR e outros. HEIC, AVIF, JPEG XL, PSD, XCF e RAW de câmera passam pelo ImageMagick |
| Vídeo e áudio | Toca com volume e velocidade, nos formatos que os seus plugins do GStreamer leem |
| PDF e quadrinhos (CBZ, CBR) | Página por página |
| Word, Writer, PowerPoint, Impress, RTF | O texto com títulos, listas e tabelas. Não mostra o layout da página |
| Excel, Calc, CSV | Uma tabela por aba |
| Texto, código, Markdown | Cores de sintaxe, e o Markdown já formatado |
| ZIP, TAR, 7z, RAR, ISO | Os arquivos de dentro, sem extrair |
| EPUB, fontes, torrents | Capa, título e autor; uma amostra da fonte; os arquivos e trackers |

Cada arquivo abre num processo separado, que não lê os seus outros arquivos nem usa a rede. Quem garante isso é o Linux, pelo Landlock, a partir do kernel 5.13. Sem Landlock, a prévia abre dentro do app.

<p align="center"><img alt="Quick Look com uma pintura numa janela grande por cima da lista de arquivos" src="site/assets/pt/quick-look.webp" width="900"></p>

## Busca

`Ctrl+F` procura pelo nome num índice que o Quack monta em segundo plano e mantém em dia enquanto está aberto. Você escolhe as pastas e os discos. Os filtros podem ser digitados ou escolhidos nos menus:

```
nota tipo:pdf data:ano
tipo:imagem tamanho:>10mb tag:vermelho
ext:rs -target
```

<p align="center"><img alt="Resultado da busca por imagens grandes em todas as pastas indexadas" src="site/assets/pt/search.webp" width="900"></p>

O campo Conteúdo procura dentro dos arquivos de texto com o ripgrep e dentro dos PDFs com o pdftotext, e diz em que página do PDF está. Ele lê os arquivos na hora da busca e não guarda nada.

## Etiquetas, desfazer e lixeira

A etiqueta fica gravada no próprio arquivo, no atributo estendido `user.quack-tags`. Ela continua lá quando você renomeia, copia ou move o arquivo para outro disco. FAT e exFAT não têm atributo estendido, então nesses a etiqueta se perde.

O histórico do desfazer fica salvo no disco. Ou seja: dá para fechar o Quack, abrir no dia seguinte e apertar `Ctrl+Z`. A lixeira é a mesma que o seu sistema já usa, e restaurar devolve o arquivo para onde ele estava. Com "Verificar cópias" ligado, o Quack compara cada arquivo copiado com o original usando BLAKE3.

## Ações rápidas

Com o botão direito em um ou mais arquivos:

| | Ações |
|---|---|
| Imagens | Converter para JPEG, PNG, WebP, AVIF ou PDF, comprimir, otimizar sem perda, ampliar, remover o fundo, remover os metadados, copiar o texto que está na imagem |
| Vídeo e áudio | Converter para MP4, GIF, MP3, FLAC ou OGG, comprimir, normalizar o volume, criar um proxy de 720p para editar |
| PDF | Juntar, extrair páginas, comprimir, transformar as páginas em PNG ou CBZ, copiar o texto de um escaneado |
| Qualquer arquivo | Enviar para o celular: você aponta a câmera para o código na tela e ele baixa o arquivo pela mesma rede. Compactar e extrair, com senha se quiser. Com vários selecionados, `F2` renomeia em lote |
| Pastas | Procurar duplicados |

Dá para criar as suas em Configurações, na página Ações, e dar um atalho para cada uma. Esta salva o áudio de um vídeo ao lado dele:

```
ffmpeg -i %f -vn %n.mp3
```

`%f` roda o comando uma vez por arquivo e `%F` roda uma vez só, com todos. `%n` é o caminho sem a extensão, `%d` é a pasta e `%%` é um sinal de porcento. O comando não passa por shell, então nome de arquivo com espaço ou aspas continua sendo um argumento só.

## Discos e servidores

O Quack monta, desbloqueia, renomeia, formata, verifica e desliga com segurança discos externos pelo udisks2. Ele se recusa a formatar ou reparar disco interno. Uma ISO abre como disco, e dá para gravar uma imagem num pendrive.

Com o GVfs instalado, `Ctrl+K` conecta em endereços `smb://`, `sftp://`, `ftp://`, `dav://` e `davs://`.

## Janelas de Abrir e Salvar

O Quack também pode ser a janela que os outros apps mostram na hora de abrir ou salvar um arquivo. O instalador não configura isso, porque a escolha fica num arquivo que também controla o compartilhamento de tela. À mão, são três passos.

1. Registre o Quack no portal:

   ```sh
   raw=https://raw.githubusercontent.com/pedronalis/quack-fm/main/packaging
   name=org.freedesktop.impl.portal.desktop.quack.service
   services=~/.local/share/dbus-1/services
   curl -fsSL $raw/quack.portal | sudo tee /usr/share/xdg-desktop-portal/portals/quack.portal
   mkdir -p $services
   curl -fsSL $raw/$name | sed "s|@QUACK_BIN@|$HOME/.local/bin/quack|" > $services/$name
   ```

2. Ache o `portals.conf` que o seu ambiente usa, como `~/.config/xdg-desktop-portal/hyprland-portals.conf`, e ponha esta linha em `[preferred]`:

   ```ini
   org.freedesktop.impl.portal.FileChooser=quack
   ```

   Só vale o primeiro arquivo encontrado. Se você não tem nenhum em `~/.config`, comece por uma cópia do que está em `/usr/share/xdg-desktop-portal/`, senão o compartilhamento de tela pode parar.

3. Reinicie o portal com `systemctl --user restart xdg-desktop-portal`.

O Firefox também precisa de `widget.use-xdg-desktop-portal.file-picker` em `1` no `about:config`, e os apps em GTK 3 precisam de `GTK_USE_PORTAL=1`. No Hyprland, deixe a janela flutuando com uma regra para a classe `quack-picker`.

Para voltar atrás, troque a linha para `gtk`, apague os dois arquivos do passo 1 e reinicie o portal.

## Atalhos

| Teclas | Ação |
|---|---|
| `Espaço` | Quick Look |
| Setas, `Enter` | Andar e abrir |
| `Ctrl+↑`, `Backspace` | Pasta acima |
| `Ctrl+[`, `Ctrl+]` | Voltar e avançar |
| `Ctrl+L` | Ir para uma pasta |
| `Ctrl+F` | Buscar |
| `Ctrl+Shift+P` | Paleta de comandos |
| `Ctrl+T`, `Ctrl+W`, `Ctrl+Tab` | Aba nova, fechar, próxima |
| `Ctrl+N` | Janela nova |
| `F3` | Dois painéis |
| `F2` | Renomear |
| `Ctrl+Shift+N` | Pasta nova |
| `Ctrl+Alt+N` | Agrupar a seleção numa pasta |
| `Ctrl+D` | Duplicar |
| `Delete`, `Shift+Delete` | Lixeira, apagar de vez |
| `Ctrl+Z`, `Ctrl+Shift+Z` | Desfazer e refazer |
| `Ctrl+H` | Arquivos ocultos |
| `Ctrl+I` | Informações |
| `Ctrl+,` | Configurações |

Quase todos podem ser trocados em Configurações, na página Teclado. É lá também que você liga o andar com H, J, K e L.

## Programas opcionais

O Quack chama estes programas quando estão instalados. Se um deles falta, só para de funcionar o que depende dele, e a mensagem diz o nome.

| Programa | Para quê |
|---|---|
| poppler (`pdftoppm`, `pdftotext`) | Prévia de PDF e busca dentro de PDF |
| ripgrep (`rg`) | Busca dentro dos arquivos |
| ImageMagick | Prévia de HEIC, AVIF, PSD e RAW, conversão de imagens |
| FFmpeg | Ações de vídeo e áudio |
| 7-Zip (`7z`), `unrar` | 7z, RAR e compactado com senha |
| Tesseract | Copiar o texto de uma imagem |
| ExifTool | Remover metadados |
| `jpegoptim`, `oxipng`, `avifenc`, Ghostscript | Otimizar imagens, gravar AVIF, comprimir PDF |
| [rembg](https://github.com/danielgatis/rembg) | Remover o fundo |
| [Upscayl](https://upscayl.org) | Ampliar |
| `git` | Estado do Git ao lado do nome |
| `secret-tool` (libsecret) | Guardar senha de servidor |

## Limites conhecidos

- Só x86-64. Ainda não tem versão para ARM.
- Substituir um arquivo apaga o antigo na hora. Ele não vai para a lixeira e o desfazer não traz de volta. Vale o mesmo para os arquivos substituídos quando você junta duas pastas.
- Vídeo e áudio tocam dentro do app, fora do processo separado que as outras prévias usam. Cuidado com arquivo em que você não confia.
- Vídeo que só a sua placa de vídeo decodifica toca, mas fica sem miniatura: o processo separado não tem acesso à placa.
- O índice ocupa espaço. O meu tem 3 milhões de arquivos e pastas e pesa 1,75 GB.
- A interface só existe em inglês e português.
- Não testei com leitor de tela.
- Não tem modo administrador, então arquivo que pede root fica só para leitura.
- O envio para o celular passa pela sua rede local sem criptografia. Não use em rede que você divide com desconhecidos.

## Versão nova

O Quack não se atualiza sozinho. Em Configurações, na página Sobre, dá para ligar um aviso: uma vez por dia ele pergunta ao GitHub o número da última versão e mostra no rodapé da janela. Vem desligado.

## Onde fica cada coisa

| O quê | Onde |
|---|---|
| Configurações | `~/.config/quack/config.toml` |
| Índice e histórico do desfazer | `~/.local/share/quack/` |
| Miniaturas | `~/.cache/thumbnails/`, a mesma pasta dos outros apps |

## Compilar do código

Precisa do Rust 1.96 ou mais novo e dos cabeçalhos do GStreamer e do zstd.

```sh
# Ubuntu, Debian
sudo apt install build-essential pkg-config python3 libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev libzstd-dev
# Fedora
sudo dnf install gcc gcc-c++ make pkgconf-pkg-config python3 gstreamer1-devel gstreamer1-plugins-base-devel libzstd-devel

git clone https://github.com/pedronalis/quack-fm
cd quack-fm
cargo build --release
./install.sh
```

O `scripts/check.sh` roda o clippy e os testes, uns 800, sem abrir janela.

| Crate | O que tem |
|---|---|
| `qk-core` | Listagem, cópia, lixeira, etiquetas, configuração e compactados, sem nada de interface |
| `qk-index` | O índice em SQLite e o observador que mantém ele em dia |
| `qk-media` | Vídeo, áudio e miniaturas |
| `qk-ui` | Os widgets em egui. Eles devolvem o que a pessoa pediu e nunca tocam no disco |
| `qk-app` | A janela, as threads de trabalho, o desfazer e os serviços D-Bus |

Listar, copiar, buscar e gerar miniatura rodam em threads separadas. A thread da interface só desenha, então disco lento não trava a janela.

## Apoiar

O Quack é livre, de código aberto e feito de forma independente. Se ele te poupa tempo, dá para apoiar pelo [Ko-fi](https://ko-fi.com/pedronalis).

## Licença e contribuições

O Quack usa a **GNU General Public License v3.0 ou posterior** ([LICENSE](LICENSE), `GPL-3.0-or-later`), Copyright (c) 2026 Pedro Guina Saltareli. Relato de bug e pull request seguem o [CONTRIBUTING.md](CONTRIBUTING.md#português). Problema de segurança segue o [SECURITY.md](SECURITY.md).

A fonte da interface é a [Geist](https://github.com/vercel/geist-font), na SIL Open Font License. As pinturas e gravuras das capturas são obras em domínio público do [Cleveland Museum of Art](https://www.clevelandart.org/open-access). Finder e Quick Look são nomes da Apple, e os logos de linguagens e consoles usados como ícone de arquivo são dos donos deles. O Quack não tem ligação com nenhum deles.

## Feito com ajuda de IA

A maior parte do código Rust e dos testes do Quack foi escrita com agentes de IA. Quem decide o que entra sou eu, e eu testo e uso o Quack todo dia como meu gerenciador de arquivos.
