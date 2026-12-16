# Cambios

Formato de [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/); las versiones siguen [SemVer](https://semver.org/lang/es/).

## [Sin publicar]

### Añadido

- **Versión de día**: `T` (o el botón del pie, o la paleta de comandos) pasa de noche a día y lo guarda en `theme`: cada paleta tiene su par claro (`tokyonight-dia`, `catppuccin-dia`, `gruvbox-dia`). De día odotui pinta también el fondo, así que se ve bien en una terminal oscura. Con Omarchy se sigue el tema del sistema cuando ya es como se pide. La página web tiene su propio botón (arriba a la derecha) y arranca como el sistema.
- **Servidor, como Odoo.sh**: pestaña Servidor (`6`) y `odotui daemon`, un proceso en segundo plano que se enciende y apaga desde la TUI (`D`) y sigue vivo al cerrarla. Cuida **entornos** (una BD de un perfil, en `[[env]]` del config): «Mantener vivo» levanta su Odoo si se cae (cada 20 s, con espera creciente) y «Desplegar solo» sigue una rama y hace un **build** por cada commit nuevo: `merge --ff-only`, `-u` de los addons instalados que cambiaron, reinicio si hace falta y tests opcionales. Exige una carpeta limpia y en la rama (recomienda `git worktree`), no reintenta un commit que ya falló, guarda los 40 últimos builds con su log y avisa en el escritorio. `b` fuerza un build.
- **Página web del servidor** (`w` la activa, `W` la abre; `http://localhost:8099`): entornos con la tira de sus builds, el log de cada uno, Build / Entrar / Reiniciar y las casillas Vivo · Auto · Tests; los Odoo corriendo y los perfiles; el log del daemon, y una guía «el mejor uso de odotui». Va dentro del binario, con sus fuentes, sin nada de fuera. Solo escucha en `127.0.0.1` salvo que se configure `bind` con un `token`; las acciones exigen la cabecera `X-Odotui` y se valida el `Host`.
- **Webhooks** de GitHub y GitLab: `POST /hook/<entorno>` con el `secret` del entorno (firma `X-Hub-Signature-256`, `X-Gitlab-Token` o `?secret=`) dispara el build al instante.

- **Buscar módulos**: en Módulos, una barra de búsqueda siempre visible (`/` o clic). Busca todas las palabras, sin tildes ni mayúsculas, en el nombre técnico, el nombre visible («Facturación», en español si la BD lo tiene), la categoría y el resumen; ordena por relevancia (nombre o título exacto, luego los que empiezan así…), resalta lo encontrado y muestra «12 de 1322». Escribiendo, `↑↓` eligen fila sin salir. Chips con su cuenta: Todos · Instalados · Propios · Cambiados · Disponibles (clic o `s`). `list_modules` (MCP) busca igual y devuelve el nombre visible.
- **BDs favoritas y recientes**: `*` (o clic en ☆) marca una BD como favorita (★). La lista pone primero las favoritas y luego la usada más recientemente, así al abrir el cursor ya está en la de siempre. La columna «USADA» y el detalle dicen cuándo y para qué («hace 2 h · conectar»): cuenta conectar, correr solo esa BD, odoo shell, psql, Módulos, instalar/actualizar/desinstalar y restaurar, también cuando lo hace la IA. Se guarda por perfil en `~/.local/state/odotui/dbs.json` y sigue a la BD al renombrarla. `list_databases` usa el mismo orden y marcas.
- **Qué Odoo están corriendo**: la cabecera muestra desde cualquier pestaña si hay algún Odoo corriendo en la máquina (`● Odoo :8069`, `● 2 Odoo`, o apagado); clic para ir a Instancia. Instancia lista todos, de cualquier perfil, los contenedores docker de tus perfiles y los lanzados fuera de odotui (p. ej. con un script), con pid, puerto, si corren con una sola BD y `--dev`, y un botón para abrir cada uno. Se revisa cada 3 s leyendo `/proc` (los `shell` y las tareas `--stop-after-init` no cuentan). `status` (MCP) también los lista.
- **Una sola BD desde Instancia**: `i` (botón «Una BD…») abre un selector con filtro de las BDs de Odoo del perfil y (re)inicia Odoo solo con la elegida, como en producción; la que corre sola sale primero y «Todas las BDs» al final para volver. Arranca si está detenido y reinicia si corre.
- **Animación de entrada**: al abrir la TUI, cada borde se traza desde su esquina con una cabeza brillante y una estela que se apaga, y luego el contenido aparece en cascada con un destello del color de acento (~1,4 s). La primera vez que se entra en cada pestaña se anima su cuerpo (la cabecera y el pie no se tocan). Es un post-proceso del cuadro, así que vale para cualquier pestaña; cualquier tecla o clic la corta y además hace lo suyo, y `intro = false` la desactiva. Solo redibuja a 60 fps mientras dura.
- **Correr una sola BD**: `i` en BDs (re)inicia Odoo local solo con la base seleccionada (`-d <bd> --db-filter=^<bd>$`): las demás no aparecen ni cargan, así que tampoco corren sus crons. Reiniciar la conserva; Instancia la muestra como «solo <bd>» y `a` vuelve a todas. En MCP, `instance` acepta `database` y `status` dice con cuál corre. «Conectar» avisa si pides otra BD.
- **Conectar, como en Odoo.sh**: en BDs, `o` (o el botón «Conectar» del detalle) abre Odoo en el navegador ya dentro como el administrador, y `O` («Como…») deja elegir el usuario en un selector con filtro (admins, internos y portal). `odoo shell` crea una sesión de verdad (`Session.finalize`) sin tocar contraseñas, y un enlace local de un solo uso pone la cookie y redirige a `/web`. También como herramienta MCP `login`.

### Cambiado

- **odoo shell y psql en una ventana**: `S` y `P` ya no suspenden la TUI: el programa corre en su propia pseudoterminal y se ve en una ventana, con su historial, autocompletado y paginador. La rueda recorre hasta 10 000 líneas, arrastrar copia y los colores son los del tema. `Ctrl+C` es del programa, `Ctrl+D` sale y `Ctrl+Q` (o «Cerrar») lo termina. Si falla al conectar, la ventana se queda abierta con el error. Mientras tanto, las tareas y la IA siguen.
- **Página web, modo oscuro más legible**: más contraste en el texto, los paneles, las líneas y los botones.
- **Log de la restauración como en RDO**: lo que imprime `psql` al cargar el dump (`CREATE TABLE`, `COPY 1532`, `ALTER TABLE`…) aparece en el log en vivo, sin las líneas vacías ni los valores de los `setval`; `pg_restore` corre con `--verbose` y nombra cada tabla. El log guarda hasta 50 000 líneas para que quepa entero un dump de Odoo (~20 000).

## [0.2.0] - 2026-10-31

### Añadido

- **Backups**: crear backups desde BDs (`b`) o por MCP (`backup_database`): `.zip` compatible con el gestor de Odoo (`dump.sql`, `filestore/` y `manifest.json`) o `.dump` de `pg_dump -Fc`. Muestra los MB escritos y la compresión; si falla o se cancela no queda nada a medias.
- **Restaurar más formatos**: `.zip` del gestor de Odoo / Odoo.sh (el `dump.sql` se lee del zip sin extraerlo), `.dump` / `.backup` (`pg_restore`), `.sql` y `.sql.gz`. La lista muestra el tipo y la versión de Odoo del manifest, y el formulario avisa si no coincide con la del perfil.
- **Addons con cambios**: con `addons_host_dir` (la carpeta de addons en el host), Módulos marca con ⟳ lo instalado cuyo `__manifest__.py` tiene otra versión; `U` lo actualiza. Los addons propios que la BD aún no lista también aparecen.
- **odoo shell y psql interactivos** sobre la BD seleccionada (`S` y `P` en BDs): la TUI se suspende y vuelve intacta al salir.
- **Desinstalar módulos** (`d` en Módulos, con confirmación) y la herramienta MCP `uninstall_modules`.
- **Tracebacks**: `y` copia el último error del log, `e` muestra solo errores y un clic en una línea roja copia su traceback (`wl-copy` u OSC 52).
- **Aviso al terminar**: las tareas de más de 20 s mandan un `notify-send`.
- **IA**: `describe_model`, `find_views`, `get_view`, `module_info` y `search_records` para entender el modelo de datos sin escribir SQL; `read_logs` con `since` para leer solo lo nuevo; avance de restauraciones y backups como `notifications/progress` si la llamada trae `_meta.progressToken`.
- **Log de Odoo con colores por partes**: hora, nivel (ERROR como insignia roja, WARN en amarillo), BD, logger y mensaje; las peticiones web compactadas en método, ruta, estado HTTP coloreado, consultas y tiempo (las de 1 s o más resaltan); los tracebacks colorean archivo, línea, función y excepción, y la banda roja cubre el error entero.
- **Aviso de licencias**: antes de instalar, actualizar o testear se avisa si un addon propio declara una licencia que Odoo no acepta (falla al actualizar con un error críptico); `module_info` también lo muestra.
- **Calidad**: CI (fmt, clippy, tests y e2e contra Postgres 16), tests de la interfaz con `TestBackend`, `dev/docker-compose.yml` con Odoo 17 real y `scripts/mcp_smoke.py`, que recorre todas las herramientas MCP contra él. Releases con binarios para Linux (gnu y musl). Licencia MIT.

### Cambiado

- El botón «Restaurar aquí» de BDs ahora se llama «Restaurar».
- Validado contra Odoo 17 real (`scripts/mcp_smoke.py`: 36 ✓). La CI usa las versiones actuales de las acciones de GitHub (Node 24).
- Los errores inocuos de `transaction_timeout` (un `pg_dump` más nuevo que el servidor) no cuentan como errores al restaurar.

### Corregido

- **Neutralizar** cambia la contraseña del administrador real (`base.user_admin`). En las BDs creadas desde el gestor web su login es el email que se puso, no «admin», y antes no se cambiaba nada. El log dice con qué login entrar.
- **`run_tests`** usa un puerto HTTP propio: con `--test-enable` Odoo levanta su servidor web aunque se pida `--no-http`, y chocaba con el 8069 de la instancia en marcha.

## [0.1.0] - 2026-10-31

Primera versión: BDs (listar, duplicar, renombrar, neutralizar, borrar), restaurar carpetas `dump.sql` + `filestore/` con progreso, instancia de Odoo (docker o `odoo-bin` local) con el log en vivo, módulos (`-i` / `-u`), perfiles, paleta de comandos, mouse en todo y el servidor MCP `odotui mcp` con 20 herramientas.

[0.2.0]: https://github.com/jorge07RD/odotui/releases/tag/v0.2.0
[0.1.0]: https://github.com/jorge07RD/odotui/tree/b1b56ea
