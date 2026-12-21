/// Erros do crate. As mensagens são em português, pois aparecem para o usuário.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("modelo desconhecido: `{0}`")]
    UnknownModel(String),

    #[error("não foi possível preparar a conexão HTTP: {0}")]
    Client(reqwest::Error),

    #[error("falha de rede ao acessar {url}: {source}")]
    Network {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("o servidor respondeu HTTP {status} ao pedir {url}")]
    HttpStatus { url: String, status: u16 },

    #[error(
        "o download de `{id}` passou do limite de {limit} bytes; foi abortado e descartado (possível resposta maior que o esperado)"
    )]
    DownloadTooLarge { id: String, limit: u64 },

    #[error(
        "o pacote de `{id}` se expande além do limite de {limit} bytes; a extração foi abortada"
    )]
    ExtractTooLarge { id: String, limit: u64 },

    #[error("o pacote de `{id}` tem mais de {limit} entradas; a extração foi abortada")]
    TooManyEntries { id: String, limit: u32 },

    #[error(
        "outra instalação de `{id}` está em andamento (lock: {}). Se nenhuma estiver rodando, apague esse arquivo e tente de novo",
        .lock.display()
    )]
    Locked {
        id: String,
        lock: std::path::PathBuf,
    },

    #[error("download de {url} incompleto: recebidos {received} de {expected} bytes")]
    Incomplete {
        url: String,
        received: u64,
        expected: u64,
    },

    #[error(
        "o arquivo de `{id}` não confere com o sha256 esperado (esperado {expected}, obtido {actual}); o download foi descartado"
    )]
    Checksum {
        id: String,
        expected: String,
        actual: String,
    },

    #[error("caminho inseguro no pacote ({path}): absoluto, com `..` ou fora da pasta do modelo")]
    UnsafePath { path: String },

    #[error(
        "tipo de entrada não permitido no pacote ({path}): links simbólicos e hardlinks são recusados"
    )]
    UnsupportedEntry { path: String },

    #[error("o modelo `{id}` ficou sem os arquivos esperados: {}", .files.join(", "))]
    MissingFiles { id: String, files: Vec<String> },

    #[error("erro de disco: {0}")]
    Io(#[from] std::io::Error),

    #[error("falha interna durante a instalação: {0}")]
    Task(String),
}
