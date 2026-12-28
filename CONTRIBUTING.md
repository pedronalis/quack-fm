# Contributing

[English](#english) · [Português](#português)

<a id="english"></a>
## English

Quack is licensed under GPL-3.0-or-later, and so is everything you send.

### Reporting a bug

Open an [issue](https://github.com/pedronalis/quack-fm/issues) and tell me:

- your distribution and desktop, and whether it runs on Wayland or X11
- the version, from `quack --version`
- what you did, what you expected and what happened
- what the terminal printed, if you start `quack` from one

If a file causes the problem, attach it or tell me how to make one like it. Don't send anything private.

If Quack lost or damaged a file, put that in the title. Those come first.

### Sending a pull request

1. For anything bigger than a small fix, open an issue first so we agree on it before you write the code.
2. Fix one thing per pull request.
3. Write interface text in both languages: `tr!("English", "Português")`. If you don't speak one of them, say so and I'll write that part.
4. Run `scripts/check.sh`. It runs clippy and the tests, and doesn't open a window.
5. If you changed something on screen, attach a picture. `scripts/ui-test.sh` takes one in a hidden display.

Two rules hold everywhere in the code. The interface thread never touches the disk: it asks a worker and reads the answer on a later frame. And a file name is an `OsString` or a `PathBuf`, because a Linux file name can be invalid UTF-8.

You must be the author of what you send, or have the right to send it. AI tools are fine. You still need to understand the change and have tested it.

<a id="português"></a>
## Português

O Quack é GPL-3.0-or-later, e tudo o que você enviar também fica nessa licença.

### Relatar um bug

Abra uma [issue](https://github.com/pedronalis/quack-fm/issues) e me diga:

- a sua distribuição e o ambiente, e se roda em Wayland ou X11
- a versão, com `quack --version`
- o que você fez, o que esperava e o que aconteceu
- o que apareceu no terminal, se você abrir o `quack` por um

Se o problema vem de um arquivo, anexe ou explique como criar um parecido. Não mande nada pessoal.

Se o Quack perdeu ou estragou um arquivo, ponha isso no título. Esses eu vejo primeiro.

### Enviar um pull request

1. Para qualquer coisa maior que um conserto pequeno, abra uma issue antes, para a gente combinar antes de você escrever o código.
2. Resolva uma coisa por pull request.
3. Escreva o texto da interface nos dois idiomas: `tr!("English", "Português")`. Se você não fala um deles, avise que eu escrevo essa parte.
4. Rode `scripts/check.sh`. Ele roda o clippy e os testes, sem abrir janela.
5. Se mudou algo na tela, anexe uma imagem. O `scripts/ui-test.sh` tira uma numa tela escondida.

Duas regras valem no código inteiro. A thread da interface nunca toca no disco: ela pede para uma thread de trabalho e lê a resposta num quadro seguinte. E nome de arquivo é `OsString` ou `PathBuf`, porque nome de arquivo no Linux pode não ser UTF-8 válido.

Você precisa ser o autor do que envia, ou ter o direito de enviar. Pode usar IA. Mesmo assim, você precisa entender a mudança e ter testado.
